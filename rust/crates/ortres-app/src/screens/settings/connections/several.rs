//! `LinkSeveralEnvironments.tsx`: links the machines this app already reaches in one go.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::link::access_picker;
use super::linking::{Back, Failure, Machine, link};
use super::strings as copy;
use crate::live;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant, Dialog};

/// Pairings opened at once, so a fleet is not signed in to all at the same moment.
const AT_ONCE: usize = 4;

/// The batch is over. Holds the connections of the machines that now link back.
pub struct Finished(pub Vec<String>);

#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    /// With what became of the link back, when one was asked for.
    Linked(Option<Result<(), Failure>>),
    Failed(Failure),
}

pub struct SeveralDialog {
    source: Machine,
    machines: Vec<Machine>,
    /// Machines picked on the map that only another machine's link names.
    unlisted: usize,
    /// Lists only the machines picked before.
    only_picked: bool,
    selected: BTreeSet<String>,
    access: SharedString,
    also_back: bool,
    waiting: VecDeque<String>,
    linking: BTreeSet<String>,
    outcomes: BTreeMap<String, Outcome>,
}

impl EventEmitter<DismissEvent> for SeveralDialog {}
impl EventEmitter<Finished> for SeveralDialog {}

impl SeveralDialog {
    pub fn new(source: Machine, machines: Vec<Machine>) -> Self {
        Self {
            source,
            machines,
            unlisted: 0,
            only_picked: false,
            selected: BTreeSet::new(),
            access: "approval-required".into(),
            also_back: false,
            waiting: VecDeque::new(),
            linking: BTreeSet::new(),
            outcomes: BTreeMap::new(),
        }
    }

    /// Opens with these machines ticked, and lists no others when `only`.
    pub fn picked(mut self, environments: &[String], only: bool) -> Self {
        let is_picked = |it: &Machine| environments.contains(&it.environment_id);
        let known = self.machines.iter().filter(|it| is_picked(it)).count();
        self.unlisted = environments.len() - known.min(environments.len());
        self.selected = self
            .machines
            .iter()
            .filter(|it| is_picked(it))
            .map(|it| it.key.clone())
            .collect();
        if only {
            self.machines.retain(is_picked);
        }
        self.only_picked = only;
        self
    }

    pub fn is_busy(&self) -> bool {
        !self.linking.is_empty() || !self.waiting.is_empty()
    }

    fn is_selectable(&self, machine: &Machine) -> bool {
        machine.blocked.is_none()
            && !matches!(self.outcomes.get(&machine.key), Some(Outcome::Linked(_)))
    }

    fn selectable(&self) -> impl Iterator<Item = &Machine> {
        self.machines.iter().filter(|it| self.is_selectable(it))
    }

    fn chosen(&self) -> Vec<&Machine> {
        self.selectable()
            .filter(|it| self.selected.contains(&it.key))
            .collect()
    }

    fn toggle(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.selected.remove(key) {
            self.selected.insert(key.to_owned());
        }
        cx.notify();
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        let all: BTreeSet<String> = self.selectable().map(|it| it.key.clone()).collect();
        self.selected = if self.chosen().len() == all.len() {
            BTreeSet::new()
        } else {
            all
        };
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        self.waiting = self.chosen().into_iter().map(|it| it.key.clone()).collect();
        for key in &self.waiting {
            self.outcomes.remove(key);
        }
        self.link_next(cx);
        cx.notify();
    }

    fn link_next(&mut self, cx: &mut Context<Self>) {
        while self.linking.len() < AT_ONCE {
            let Some(key) = self.waiting.pop_front() else {
                return;
            };
            let Some(machine) = self.machines.iter().find(|it| it.key == key).cloned() else {
                continue;
            };
            self.linking.insert(key.clone());
            let source = self.source.clone();
            let access = self.access.to_string();
            let is_back_asked = self.also_back && machine.back == Back::Offered;
            live::run(
                cx,
                move |data| async move {
                    if let Err(failure) = link(&data, &source.key, &machine, &access).await {
                        return Ok(Outcome::Failed(failure));
                    }
                    let back = if is_back_asked {
                        Some(link(&data, &machine.key, &source, &access).await)
                    } else {
                        None
                    };
                    Ok(Outcome::Linked(back))
                },
                move |this: &mut Self, result, cx| {
                    let outcome =
                        result.unwrap_or_else(|error| Outcome::Failed(Failure::of(&error)));
                    this.linking.remove(&key);
                    // What failed stays ticked, so linking again tries only those.
                    if matches!(outcome, Outcome::Linked(_)) {
                        this.selected.remove(&key);
                    }
                    this.outcomes.insert(key, outcome);
                    this.link_next(cx);
                    if !this.is_busy() {
                        let back = this.outcomes.iter().filter(|(_, outcome)| {
                            matches!(outcome, Outcome::Linked(Some(Ok(()))))
                        });
                        let back = back.map(|(key, _)| key.clone()).collect();
                        cx.emit(Finished(back));
                    }
                    cx.notify();
                },
            );
        }
    }

    /// What a machine's row says, and whether that is a fault.
    fn status(&self, machine: &Machine) -> (Option<&'static str>, bool) {
        if self.linking.contains(&machine.key) || self.waiting.contains(&machine.key) {
            return (Some(copy::LINKING), false);
        }
        match self.outcomes.get(&machine.key) {
            Some(Outcome::Linked(None)) => (Some(copy::LINKED_ONE), false),
            Some(Outcome::Linked(Some(Ok(())))) => (Some(copy::LINKED_BOTH), false),
            Some(Outcome::Linked(Some(Err(_)))) => (Some(copy::LINKED_ONE_WAY), true),
            Some(Outcome::Failed(failure)) => (Some(failure.label), true),
            None => (machine.blocked, false),
        }
    }

    fn row(&self, machine: &Machine, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (status, is_fault) = self.status(machine);
        let is_open = self.is_selectable(machine);
        let trouble = match self.outcomes.get(&machine.key) {
            Some(Outcome::Failed(failure)) => failure.detail.clone(),
            Some(Outcome::Linked(Some(Err(failure)))) => {
                Some(copy::could_not_link_back(&failure.text()))
            }
            _ => None,
        };
        let muted = theme.colors.muted_foreground;
        let destructive = theme.colors.destructive;
        let key = machine.key.clone();
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .px_3()
            .py_2()
            .text_sm()
            .child(
                Checkbox::new(SharedString::from(format!("link-several-{key}")))
                    .accessibility_label(machine.label.clone())
                    .checked(is_open && self.selected.contains(&key))
                    .disabled(self.is_busy() || !is_open)
                    .on_change(cx.listener(move |this, _: &bool, _, cx| this.toggle(&key, cx))),
            )
            .child(
                Icon::new(super::machine_icon(&machine.kind))
                    .size_4()
                    .flex_none()
                    .text_color(muted),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(machine.label.clone()),
                    )
                    .children(trouble.map(|it| div().text_xs().text_color(destructive).child(it))),
            )
            .children(status.map(|it| {
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(if is_fault { destructive } else { muted })
                    .child(it)
            }))
    }

    fn summary(&self) -> Option<String> {
        if self.outcomes.is_empty() || self.is_busy() {
            return None;
        }
        let linked = |it: &&Outcome| matches!(it, Outcome::Linked(_));
        let count = self.outcomes.values().filter(linked).count();
        let one_way = |it: &&Outcome| matches!(it, Outcome::Linked(Some(Err(_))));
        let mut said = copy::linked_of(count, self.outcomes.len());
        let one_way = self.outcomes.values().filter(one_way).count();
        if one_way > 0 {
            said = format!("{said} {}", copy::no_way_back(one_way));
        }
        Some(said)
    }
}

impl Render for SeveralDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let is_busy = self.is_busy();
        let note = |text: String| {
            div()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(text)
        };
        let chosen = self.chosen().len();
        let selectable = self.selectable().count();
        let machines = if self.machines.is_empty() {
            note(
                if self.only_picked {
                    copy::NONE_CONNECTED
                } else {
                    copy::NO_OTHER_MACHINES
                }
                .to_owned(),
            )
        } else {
            let mut rows = Vec::new();
            for (index, machine) in self.machines.iter().enumerate() {
                rows.push(self.row(machine, &theme, cx).when(index > 0, |it| {
                    it.border_t_1().border_color(theme.colors.border)
                }));
            }
            let label = if chosen == selectable && selectable > 0 {
                copy::SELECT_NONE
            } else {
                copy::SELECT_ALL
            };
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .child(copy::MACHINES)
                        .child(
                            Button::new("link-several-all")
                                .label(label)
                                .variant(ButtonVariant::GhostMuted)
                                .size(ButtonSize::Xs)
                                .disabled(is_busy || selectable == 0)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.toggle_all(cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .id("link-several-machines")
                        .max_h(px(288.))
                        .overflow_y_scroll()
                        .rounded(theme.sizes.radius_lg)
                        .border_1()
                        .border_color(theme.colors.border)
                        .children(rows),
                )
        };
        let this = cx.weak_entity();
        let access = access_picker(&self.access, is_busy, &theme, move |access, cx| {
            let access = access.clone();
            let _ = this.update(cx, |this, cx| {
                this.access = access;
                cx.notify();
            });
        });
        let can_go_back = |it: &&Machine| it.back == Back::Offered;
        let is_back_offered = self.selectable().any(|it| can_go_back(&it));
        let one_way = chosen - self.chosen().into_iter().filter(can_go_back).count();
        let source = self.source.label.clone();
        let back = is_back_offered.then(|| {
            let mut detail = copy::agents_there_too(&source);
            if self.also_back && one_way > 0 {
                detail = format!("{detail} {}", copy::stays_one_way(one_way));
            }
            back_choice(
                self.also_back,
                is_busy,
                copy::each_back_to(&source),
                detail,
                &theme,
                cx.listener(|this, on: &bool, _, cx| {
                    this.also_back = *on;
                    cx.notify();
                }),
            )
        });
        let body = div()
            .flex()
            .flex_col()
            .gap_4()
            .px_6()
            .pb_6()
            .child(machines)
            .when(self.unlisted > 0, |it| {
                it.child(note(copy::not_listed(self.unlisted)))
            })
            .children(self.summary().map(note))
            .child(access)
            .children(back);
        let is_done = !self.outcomes.is_empty();
        let footer = div()
            .flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("link-several-cancel")
                    .label(if is_done { copy::DONE } else { copy::CANCEL })
                    .variant(ButtonVariant::Outline)
                    .disabled(is_busy)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DismissEvent))),
            )
            .when(is_busy || !is_done || chosen > 0, |it| {
                it.child(
                    Button::new("link-several-submit")
                        .label(if is_busy {
                            copy::LINKING.to_owned()
                        } else {
                            copy::link_machines(chosen)
                        })
                        .disabled(is_busy || chosen == 0)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit(cx))),
                )
            });
        let this = cx.weak_entity();
        Dialog::new("link-several")
            .open(true)
            .title(copy::link_several_title(&source))
            .description(copy::LINK_SEVERAL_DESCRIPTION)
            .child(body)
            .footer(footer)
            .on_open_change(move |is_open, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    if !is_open && !this.is_busy() {
                        cx.emit(DismissEvent);
                    }
                });
            })
    }
}

/// The tick that also makes the link back.
pub fn back_choice(
    is_on: bool,
    is_busy: bool,
    title: String,
    detail: String,
    theme: &Theme,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex()
        .items_start()
        .gap(px(10.))
        .text_sm()
        .child(
            Checkbox::new("link-back")
                .accessibility_label(title.clone())
                .checked(is_on)
                .disabled(is_busy)
                .on_change(on_change),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(detail),
                ),
        )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;
    use crate::data::DataError;
    use ortres_client::connection::RpcError;

    fn machine(key: &str, blocked: Option<&'static str>) -> Machine {
        Machine {
            key: key.to_owned(),
            environment_id: format!("environment-{key}"),
            label: key.to_owned(),
            kind: "server".to_owned(),
            urls: vec![format!("http://{key}.example.com:3773")],
            is_linked: false,
            can_mint: blocked.is_none(),
            blocked,
            through: None,
            back: Back::Hidden,
        }
    }

    #[test]
    fn machines_that_need_a_code_are_counted_and_blocked_ones_stay_unticked() {
        let machines = vec![
            machine("a", None),
            machine("b", Some(copy::ALREADY)),
            machine("c", None),
        ];
        let picked = ["environment-a", "environment-b", "environment-far"].map(str::to_owned);
        let mut dialog =
            SeveralDialog::new(machine("source", None), machines).picked(&picked, true);
        assert_eq!(dialog.machines.len(), 2);
        assert_eq!(dialog.unlisted, 1);
        assert_eq!(dialog.chosen(), [&machine("a", None)]);

        let failure = Failure {
            label: copy::UNREACHABLE,
            detail: None,
        };
        let outcomes = [
            ("a", Outcome::Failed(failure.clone())),
            ("c", Outcome::Linked(Some(Err(failure)))),
        ];
        dialog.outcomes = outcomes.map(|(key, it)| (key.to_owned(), it)).into();
        assert_eq!(
            dialog.summary().unwrap(),
            "Linked 1 of 2. The ones that failed stay selected, so you can try them again. 1 machine could not link back."
        );
    }

    #[test]
    fn only_a_link_error_passes_its_words_on() {
        let error = |error| DataError::Rpc {
            method: "peerLinks.link".to_owned(),
            error: RpcError::Fail(error),
        };
        let refused = json!({
            "_tag": "PeerLinkError",
            "reason": "pairing_rejected",
            "message": "The code was refused.",
        });
        let failure = Failure::of(&error(refused));
        assert_eq!(failure.label, copy::CODE_REFUSED);
        assert_eq!(failure.text(), "The code was refused.");
        let other = json!({ "_tag": "Other", "message": "pairingCode: ABCD" });
        assert_eq!(Failure::of(&error(other)).text(), copy::COULD_NOT_LINK);
    }
}
