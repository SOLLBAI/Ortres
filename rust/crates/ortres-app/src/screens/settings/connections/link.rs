//! The dialog that links one environment to another: `LinkEnvironmentDialog` in
//! `LinkedEnvironmentsSettings.tsx`.

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::linking::{Back, Machine, destination, link, mint};
use super::rules::link_destination;
use super::several::back_choice;
use super::strings as copy;
use crate::data::DataError;
use crate::live;
use crate::theme::Theme;
use crate::ui::input::{InputField, input_state};
use crate::ui::{Alert, AlertVariant, Button, ButtonVariant, Choice, Dialog};

const ANOTHER: &str = "another-address";

/// The link is made.
pub struct Linked {
    pub label: String,
    /// The connection of the machine, when this app has one.
    pub target: Option<String>,
    /// What became of the link back, when one was asked for.
    pub back: Option<Result<(), String>>,
}

pub struct LinkDialog {
    /// The environment whose agents get the link.
    source: Machine,
    machines: Vec<Machine>,
    choice: Option<String>,
    address: Entity<InputState>,
    code: Entity<InputState>,
    access: SharedString,
    also_back: bool,
    error: Option<SharedString>,
    is_busy: bool,
    /// Machines that gave no code, so the dialog asks for one.
    refused: Vec<String>,
    /// Machines another environment could get no code from.
    refused_through: Vec<String>,
    _events: [Subscription; 2],
}

/// Where the pairing code comes from.
enum Code {
    Typed(String),
    Mint(String),
    Through { via: String, label: String },
}

enum Answer {
    Linked(Linked),
    NoCode,
    NoCodeThrough { via: String },
}

impl EventEmitter<DismissEvent> for LinkDialog {}
impl EventEmitter<Linked> for LinkDialog {}

impl LinkDialog {
    pub fn new(
        source: Machine,
        machines: Vec<Machine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address = input_state(window, cx, copy::ADDRESS_HINT);
        let code = input_state(window, cx, copy::CODE_HINT);
        let redraw =
            |_: &mut Self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            };
        let events = [cx.subscribe(&address, redraw), cx.subscribe(&code, redraw)];
        let choice = machines.is_empty().then(|| ANOTHER.to_owned());
        Self {
            source,
            machines,
            choice,
            address,
            code,
            access: "approval-required".into(),
            also_back: false,
            error: None,
            is_busy: false,
            refused: Vec::new(),
            refused_through: Vec::new(),
            _events: events,
        }
    }

    /// Opens with this machine chosen.
    pub fn pick(mut self, key: &str) -> Self {
        self.choice = Some(key.to_owned());
        self
    }

    /// Opens for a machine this app has no entry for.
    pub fn at(mut self, address: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        self.choice = Some(ANOTHER.to_owned());
        let address = address.to_owned();
        self.address
            .update(cx, |state, cx| state.set_value(address, window, cx));
        self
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

    /// This app's own session there comes first: it needs no third machine.
    fn through(&self) -> Option<&(String, String)> {
        let machine = self.machine().filter(|_| !self.can_mint())?;
        let is_refused = self.refused_through.contains(&machine.key);
        machine.through.as_ref().filter(|_| !is_refused)
    }

    fn typed(&self, state: &Entity<InputState>, cx: &App) -> String {
        state.read(cx).value().trim().to_owned()
    }

    fn is_ready(&self, cx: &App) -> bool {
        if self.through().is_some() {
            return true;
        }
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
        let access = self.access.to_string();
        let machine = self.machine().cloned();
        let input = match &machine {
            // A typed address links alone: only this app's own addresses name a machine.
            Some(machine) if !machine.urls.is_empty() => destination(machine, &access),
            _ => json!({ "url": self.typed(&self.address, cx), "access": access }),
        };
        let code = match (&machine, self.through()) {
            (_, Some((via, label))) => Code::Through {
                via: via.clone(),
                label: label.clone(),
            },
            (Some(machine), None) if self.can_mint() => Code::Mint(machine.key.clone()),
            _ => Code::Typed(self.typed(&self.code, cx)),
        };
        let source = self.source.clone();
        let is_back_asked = self.also_back;
        let target = machine.clone();
        live::run(
            cx,
            move |data| async move {
                let mut input = input;
                match code {
                    Code::Typed(code) => input["pairingCode"] = json!(code),
                    Code::Mint(key) => match mint(&data, &key, &access).await {
                        Some(code) => input["pairingCode"] = json!(code),
                        None => return Ok(Answer::NoCode),
                    },
                    Code::Through { via, label } => {
                        let environment = machine.as_ref().map(|it| &it.environment_id);
                        let asked = json!({ "environmentId": environment, "access": access });
                        let answer = data.call(Some(&via), "peerLinks.pairLink", asked).await;
                        match answer.ok().and_then(|it| from_answer(&it, &access)) {
                            Some(paired) => input = paired,
                            None => return Ok(Answer::NoCodeThrough { via: label }),
                        }
                    }
                }
                let made = data
                    .call(Some(&source.key), "peerLinks.link", input)
                    .await?;
                // A typed address can answer as another machine: that one gets no link back.
                let back = match &machine {
                    Some(machine)
                        if is_back_asked
                            && machine.back == Back::Offered
                            && made["environmentId"] == machine.environment_id.as_str() =>
                    {
                        let back = link(&data, &machine.key, &source, &access).await;
                        Some(back.map_err(|failure| failure.text()))
                    }
                    _ => None,
                };
                Ok(Answer::Linked(Linked {
                    label: made["label"].as_str().unwrap_or_default().to_owned(),
                    target: machine.map(|it| it.key),
                    back,
                }))
            },
            move |this: &mut Self, result: Result<Answer, DataError>, cx| {
                this.is_busy = false;
                let key = target.map(|it| it.key);
                match result {
                    Ok(Answer::Linked(linked)) => cx.emit(linked),
                    Ok(Answer::NoCode) => {
                        this.refused.extend(key);
                        this.error = Some(copy::NO_CODE.into());
                    }
                    Ok(Answer::NoCodeThrough { via }) => {
                        this.refused_through.extend(key);
                        this.error = Some(copy::no_code_through(&via).into());
                    }
                    Err(error) => this.error = Some(error.to_string().into()),
                }
                cx.notify();
            },
        );
    }
}

/// What `peerLinks.pairLink` got from the machine, as the input that links to it.
fn from_answer(answer: &Value, access: &str) -> Option<Value> {
    let urls = answer["urls"].as_array().filter(|it| !it.is_empty())?;
    if answer["type"] != "credential" {
        return None;
    }
    let mut input = json!({
        "url": urls[0],
        "expectedEnvironmentId": answer["environmentId"],
        "expectedLabel": answer["label"],
        "pairingCode": answer["credential"],
        "access": access,
    });
    if urls.len() > 1 {
        input["alternateUrls"] = json!(urls[1..]);
    }
    Some(input)
}

/// `LinkAccessPicker`: what agents may do on the other machine.
pub fn access_picker(
    access: &SharedString,
    is_disabled: bool,
    theme: &Theme,
    on_pick: impl Fn(&SharedString, &mut App) + 'static,
) -> Div {
    let meaning = copy::ACCESS
        .iter()
        .find(|(value, _, _)| *value == access.as_ref())
        .map_or("", |(_, _, meaning)| meaning);
    labelled(copy::ACCESS_QUESTION)
        .child(
            Choice::new("link-access", access.clone())
                .options(copy::ACCESS.map(|(value, label, _)| (value, label)))
                .disabled(is_disabled)
                .aria_label(copy::ACCESS_QUESTION)
                .on_pick(move |access, _, cx| on_pick(access, cx)),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(format!("{meaning} {}", copy::ACCESS_NOTE)),
        )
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
                                // The tick names one machine and does not carry over.
                                this.also_back = false;
                                cx.notify();
                            });
                        }),
                ),
            );
        }
        if machine.as_ref().is_some_and(|it| it.is_linked) {
            body = body.child(note(copy::ALREADY_LINKED.into()));
        }
        let through = self.through().map(|it| it.1.clone());
        if let (Some(via), Some(machine)) = (&through, &machine) {
            body = body.child(note(copy::code_through(via, &machine.label).into()));
        }
        if self.needs_address() && through.is_none() {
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
        if self.choice.is_some() && !self.can_mint() && through.is_none() {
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
        let access = access_picker(&self.access, self.is_busy, &theme, move |access, cx| {
            let access = access.clone();
            picked.update(cx, |this, cx| {
                this.access = access;
                cx.notify();
            });
        });
        let source = &self.source.label;
        let back = machine.as_ref().and_then(|machine| match &machine.back {
            Back::Hidden => None,
            Back::Blocked(reason) => Some(note(reason.clone().into())),
            Back::Offered => Some(back_choice(
                self.also_back,
                self.is_busy,
                copy::also_back(&machine.label, source),
                copy::agents_back(&machine.label, source),
                &theme,
                cx.listener(|this, on: &bool, _, cx| {
                    this.also_back = *on;
                    cx.notify();
                }),
            )),
        });
        body = body
            .child(access)
            .children(back)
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
            .title(copy::link_title(&self.source.label, target))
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
