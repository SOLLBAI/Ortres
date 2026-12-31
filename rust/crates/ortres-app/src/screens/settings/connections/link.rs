//! The dialog that links one environment to another: `LinkEnvironmentDialog` in
//! `LinkedEnvironmentsSettings.tsx`.

use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::connection::HttpError;
use serde_json::{Value, json};

use super::rules::link_destination;
use super::strings as copy;
use crate::data::DataError;
use crate::live;
use crate::theme::Theme;
use crate::ui::input::{InputField, input_state};
use crate::ui::{Alert, AlertVariant, Button, ButtonVariant, Choice, Dialog};

const ANOTHER: &str = "another-address";
const MINT_TIMEOUT: Duration = Duration::from_secs(8);

/// A machine to link to.
#[derive(Clone, Debug, PartialEq)]
pub struct Machine {
    /// The name this app has for its connection.
    pub key: String,
    pub environment_id: String,
    pub label: String,
    pub urls: Vec<String>,
    pub is_linked: bool,
    /// This app is connected there and may ask it for a pairing code.
    pub can_mint: bool,
}

pub struct Linked(pub String);

pub struct LinkDialog {
    /// The connection whose agents get the link.
    source: String,
    source_label: String,
    machines: Vec<Machine>,
    choice: Option<String>,
    address: Entity<InputState>,
    code: Entity<InputState>,
    access: SharedString,
    error: Option<SharedString>,
    is_busy: bool,
    /// Machines that gave no code, so the dialog asks for one.
    refused: Vec<String>,
    _events: [Subscription; 2],
}

impl EventEmitter<DismissEvent> for LinkDialog {}
impl EventEmitter<Linked> for LinkDialog {}

impl LinkDialog {
    pub fn new(
        source: String,
        source_label: String,
        machines: Vec<Machine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address = input_state(window, cx, copy::ADDRESS_HINT);
        let code = input_state(window, cx, copy::CODE_HINT);
        let redraw =
            |_: &mut Self, _: &Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            };
        let events = [cx.subscribe(&address, redraw), cx.subscribe(&code, redraw)];
        let choice = machines.is_empty().then(|| ANOTHER.to_owned());
        Self {
            source,
            source_label,
            machines,
            choice,
            address,
            code,
            access: "approval-required".into(),
            error: None,
            is_busy: false,
            refused: Vec::new(),
            _events: events,
        }
    }

    fn machine(&self) -> Option<&Machine> {
        let choice = self.choice.as_ref()?;
        self.machines.iter().find(|it| it.key == *choice)
    }

    fn needs_address(&self) -> bool {
        self.choice.is_some() && self.machine().is_none_or(|it| it.urls.is_empty())
    }

    /// Only at the addresses this app has: anything can answer at one that was typed in.
    fn can_mint(&self) -> bool {
        !self.needs_address()
            && self
                .machine()
                .is_some_and(|it| it.can_mint && !self.refused.contains(&it.key))
    }

    fn typed(&self, state: &Entity<InputState>, cx: &App) -> String {
        state.read(cx).value().trim().to_owned()
    }

    fn is_ready(&self, cx: &App) -> bool {
        self.choice.is_some()
            && (!self.needs_address() || !self.typed(&self.address, cx).is_empty())
            && (self.can_mint() || !self.typed(&self.code, cx).is_empty())
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.is_busy || !self.is_ready(cx) {
            return;
        }
        self.is_busy = true;
        self.error = None;
        cx.notify();
        let mut input = json!({ "access": self.access.as_ref() });
        match self.machine() {
            Some(machine) if !machine.urls.is_empty() => {
                input["url"] = json!(machine.urls[0]);
                if machine.urls.len() > 1 {
                    input["alternateUrls"] = json!(machine.urls[1..]);
                }
                input["expectedEnvironmentId"] = json!(machine.environment_id);
                input["expectedLabel"] = json!(machine.label);
            }
            _ => input["url"] = json!(self.typed(&self.address, cx)),
        }
        match self.machine().filter(|_| self.can_mint()) {
            Some(machine) => self.mint(machine.key.clone(), input, cx),
            None => {
                input["pairingCode"] = json!(self.typed(&self.code, cx));
                self.link(input, cx);
            }
        }
    }

    /// `createPeerPairingCodeCommand`: a code from the other machine that only makes this link.
    fn mint(&mut self, machine: String, mut input: Value, cx: &mut Context<Self>) {
        let access = self.access.to_string();
        let body = json!({ "label": "Ortres link", "access": access, "purpose": "peer-link" });
        let key = machine.clone();
        live::run(
            cx,
            move |data| async move {
                let session = data
                    .environment(Some(&key))?
                    .session()
                    .ok_or(DataError::NotConnected)?;
                let answer: Result<Value, HttpError> = session
                    .http()
                    .post(&["api", "auth", "pairing-token"], &body, MINT_TIMEOUT)
                    .await;
                Ok(answer)
            },
            move |this: &mut Self, result, cx| {
                let minted = result.ok().and_then(Result::ok).filter(|minted| {
                    minted["purpose"] == "peer-link" && minted["access"] == access.as_str()
                });
                let code = minted.and_then(|it| it["credential"].as_str().map(str::to_owned));
                match code {
                    Some(code) => {
                        input["pairingCode"] = json!(code);
                        this.link(input, cx);
                    }
                    None => {
                        this.is_busy = false;
                        this.refused.push(machine);
                        this.error = Some(copy::NO_CODE.into());
                        cx.notify();
                    }
                }
            },
        );
    }

    fn link(&mut self, input: Value, cx: &mut Context<Self>) {
        let source = self.source.clone();
        live::run(
            cx,
            move |data| async move { data.call(Some(&source), "peerLinks.link", input).await },
            |this: &mut Self, result, cx| {
                this.is_busy = false;
                match result {
                    Ok(link) => cx.emit(Linked(
                        link["label"].as_str().unwrap_or_default().to_owned(),
                    )),
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            },
        );
    }
}

fn labelled(label: &'static str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(label))
}

impl Render for LinkDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let this = cx.entity();
        let note = |text: SharedString| {
            div()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(text)
        };
        let machine = self.machine().cloned();
        let mut body = div().flex().flex_col().gap_4().px_6().pb_6();
        if !self.machines.is_empty() {
            let picked = this.clone();
            let known = self
                .machines
                .iter()
                .map(|it| (it.key.clone(), it.label.clone()));
            let mut options: Vec<(String, String)> = known.collect();
            options.push((ANOTHER.to_owned(), copy::ANOTHER_ADDRESS.to_owned()));
            if self.choice.is_none() {
                options.insert(0, (String::new(), copy::CHOOSE_MACHINE.to_owned()));
            }
            body = body.child(
                labelled(copy::MACHINE).child(
                    Choice::new("link-machine", self.choice.clone().unwrap_or_default())
                        .options(options)
                        .disabled(self.is_busy)
                        .aria_label(copy::MACHINE)
                        .on_pick(move |key, _, cx| {
                            let key = Some(key.to_string()).filter(|key| !key.is_empty());
                            picked.update(cx, |this, cx| {
                                this.choice = key;
                                cx.notify();
                            });
                        }),
                ),
            );
        }
        if machine.as_ref().is_some_and(|it| it.is_linked) {
            body = body.child(note(copy::ALREADY_LINKED.into()));
        }
        if self.needs_address() {
            let address = self.typed(&self.address, cx);
            body = body
                .child(
                    labelled(copy::ADDRESS)
                        .child(
                            InputField::new("link-address", self.address.clone())
                                .disabled(self.is_busy)
                                .aria_label(copy::ADDRESS),
                        )
                        .children(
                            machine
                                .as_ref()
                                .map(|it| note(copy::no_address(&it.label).into())),
                        ),
                )
                .when(!address.is_empty(), |it| {
                    it.child(
                        Alert::new("link-address-warning")
                            .variant(AlertVariant::Warning)
                            .title(copy::CHECK_ADDRESS)
                            .description(copy::unconfirmed(&link_destination(&address))),
                    )
                });
        }
        if self.choice.is_some() && !self.can_mint() {
            let help = match &machine {
                Some(machine) => copy::create_link_there(&machine.label),
                None => copy::CODE_FROM_THERE.to_owned(),
            };
            body = body.child(
                labelled(copy::PAIRING_CODE)
                    .child(
                        InputField::new("link-code", self.code.clone())
                            .disabled(self.is_busy)
                            .aria_label(copy::PAIRING_CODE),
                    )
                    .child(note(help.into())),
            );
        }
        let picked = this.clone();
        let meaning = copy::ACCESS
            .iter()
            .find(|(value, _, _)| *value == self.access.as_ref())
            .map_or("", |(_, _, meaning)| meaning);
        body = body
            .child(
                labelled(copy::ACCESS_QUESTION)
                    .child(
                        Choice::new("link-access", self.access.clone())
                            .options(copy::ACCESS.map(|(value, label, _)| (value, label)))
                            .disabled(self.is_busy)
                            .aria_label(copy::ACCESS_QUESTION)
                            .on_pick(move |access, _, cx| {
                                let access = access.clone();
                                picked.update(cx, |this, cx| {
                                    this.access = access;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(note(format!("{meaning} {}", copy::ACCESS_NOTE).into())),
            )
            .children(self.error.clone().map(|error| {
                Alert::error("link-error")
                    .title(copy::LINK_FAILED)
                    .description(error)
            }));
        let footer = div()
            .flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("link-cancel")
                    .label(copy::CANCEL)
                    .variant(ButtonVariant::Outline)
                    .disabled(self.is_busy)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DismissEvent))),
            )
            .child(
                Button::new("link-submit")
                    .label(if self.is_busy {
                        copy::LINKING
                    } else {
                        copy::LINK
                    })
                    .disabled(self.is_busy || !self.is_ready(cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit(cx))),
            );
        let target = machine.as_ref().map(|it| it.label.as_str());
        Dialog::new("link-environment")
            .open(true)
            .title(copy::link_title(&self.source_label, target))
            .description(copy::LINK_DESCRIPTION)
            .child(body)
            .footer(footer)
            .on_open_change(move |is_open, _, cx| {
                this.update(cx, |this, cx| {
                    if !is_open && !this.is_busy {
                        cx.emit(DismissEvent);
                    }
                });
            })
    }
}
