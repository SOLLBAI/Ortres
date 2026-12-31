//! `UsagePriceOverrides.tsx`: own prices and mappings of models, saved on the chosen servers.

use std::collections::{BTreeSet, HashMap};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use super::prices::{
    self, Cell, Draft, FIELDS, Field, Plan, Target, alias_cell, custom_models, price_cell,
};
use super::{environments, strings as copy};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::dialog::DialogVariant;
use crate::ui::input::{InputField, InputFont, InputSize, input_state};
use crate::ui::{Button, ButtonSize, ButtonVariant, Dialog, IconButton};

const MODEL: &str = "model";
const ALIAS: &str = "alias";

#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    Saving,
    Saved,
    Failed(String),
}

/// The last save, until something is edited.
struct Attempt {
    drafts: Vec<Draft>,
    destinations: Vec<(String, String)>,
    outcomes: HashMap<String, Outcome>,
}

/// What all rows of the table are drawn with.
struct Sheet<'a> {
    chosen: &'a [Target],
    is_locked: bool,
    theme: &'a Theme,
}

struct CellInput {
    state: Entity<InputState>,
    /// What the field held before the last change.
    last: String,
    _events: Subscription,
}

pub struct PriceDialog {
    recorded: Option<Vec<Target>>,
    /// `None` is every server.
    selected: Option<BTreeSet<String>>,
    drafts: Vec<Draft>,
    next_row: usize,
    attempt: Option<Attempt>,
    /// By the id of the row and the key of the column.
    inputs: HashMap<(String, &'static str), CellInput>,
    /// What the servers had when the fields were made.
    seen: Vec<Target>,
    _live: Subscription,
}

impl EventEmitter<DismissEvent> for PriceDialog {}

/// The servers as places to save prices on.
fn targets(cx: &App) -> Vec<Target> {
    environments(cx)
        .iter()
        .map(|it| Target::read(&it.id, &it.label, it.config.as_deref(), it.read_only))
        .collect()
}

impl PriceDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            recorded: None,
            selected: None,
            drafts: Vec::new(),
            next_row: 0,
            attempt: None,
            inputs: HashMap::new(),
            seen: Vec::new(),
            _live: cx.observe_global::<Live>(|_, cx| cx.notify()),
        }
    }

    pub fn recorded(targets: Vec<Target>, cx: &mut Context<Self>) -> Self {
        Self {
            recorded: Some(targets),
            ..Self::new(cx)
        }
    }

    fn targets(&self, cx: &App) -> Vec<Target> {
        self.recorded.clone().unwrap_or_else(|| targets(cx))
    }

    fn chosen(&self, targets: Vec<Target>) -> Vec<Target> {
        match &self.selected {
            None => targets,
            Some(ids) => targets
                .into_iter()
                .filter(|target| ids.contains(&target.id))
                .collect(),
        }
    }

    fn is_pending(&self) -> bool {
        self.attempt
            .as_ref()
            .is_some_and(|it| it.outcomes.values().any(|it| *it == Outcome::Saving))
    }

    fn failed(&self) -> Vec<(String, String)> {
        let Some(attempt) = &self.attempt else {
            return Vec::new();
        };
        let has_failed = |id: &String| matches!(attempt.outcomes.get(id), Some(Outcome::Failed(_)));
        attempt
            .destinations
            .iter()
            .filter(|(id, _)| has_failed(id))
            .cloned()
            .collect()
    }

    fn staged(&self) -> Vec<Draft> {
        let drafts = self.drafts.iter();
        drafts.filter(|draft| !draft.is_empty()).cloned().collect()
    }

    /// The saved rows with their edits, then the new ones.
    fn rows(&self, chosen: &[Target]) -> Vec<Draft> {
        let new = || self.drafts.iter().filter(|draft| draft.is_new);
        let is_repeated =
            |model: &str| self.attempt.is_some() && new().any(|draft| draft.model.trim() == model);
        custom_models(chosen)
            .iter()
            .filter(|model| !is_repeated(model))
            .map(|model| {
                let stored = Draft::of(model);
                let edited = self.drafts.iter().find(|draft| draft.id == stored.id);
                edited.cloned().unwrap_or(stored)
            })
            .chain(new().cloned())
            .collect()
    }

    fn update(&mut self, draft: Draft, cx: &mut Context<Self>) {
        match self.drafts.iter().position(|it| it.id == draft.id) {
            Some(at) if draft.is_untouched() => {
                self.drafts.remove(at);
            }
            Some(at) => self.drafts[at] = draft,
            None if draft.is_untouched() => {}
            None => self.drafts.push(draft),
        }
        self.attempt = None;
        cx.notify();
    }

    pub(super) fn discard(&mut self, cx: &mut Context<Self>) {
        self.drafts.clear();
        self.inputs.clear();
        self.attempt = None;
        cx.notify();
    }

    fn edit(&mut self, row: &str, column: &'static str, value: String, cx: &mut Context<Self>) {
        let chosen = self.chosen(self.targets(cx));
        let Some(mut draft) = self.rows(&chosen).into_iter().find(|it| it.id == row) else {
            return;
        };
        let is_saved = |cell: Cell, is_new: bool| !is_new && cell.is_saved(&value);
        if column == MODEL {
            draft.model = value;
        } else if column == ALIAS {
            if is_saved(alias_cell(&chosen, &draft.model), draft.is_new) {
                draft.alias = None;
                // A mapping put back hides the prices, so what was typed there goes too.
                if !value.is_empty() {
                    draft.values.clear();
                }
            } else {
                draft.alias = Some(value.clone());
            }
            if !value.trim().is_empty() {
                self.inputs
                    .retain(|(id, column), _| id != row || matches!(*column, MODEL | ALIAS));
            }
        } else if let Some(field) = FIELDS.iter().find(|field| field.key == column) {
            if is_saved(price_cell(&chosen, &draft.model, field), draft.is_new) {
                draft.values.remove(field.key);
            } else {
                draft.values.insert(field.key, value);
            }
        }
        self.update(draft, cx);
    }

    fn input(
        &mut self,
        row: &str,
        column: &'static str,
        value: &str,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let key = (row.to_owned(), column);
        if let Some(input) = self.inputs.get(&key) {
            return input.state.clone();
        }
        let state = input_state(window, cx, placeholder);
        if !value.is_empty() {
            state.update(cx, |state, cx| {
                state.set_value(value.to_owned(), window, cx)
            });
        }
        let changed = key.clone();
        let events = cx.subscribe_in(&state, window, move |this, state, event, window, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            let value = state.read(cx).value().to_string();
            let Some(input) = this.inputs.get_mut(&changed) else {
                return;
            };
            if value == input.last {
                return;
            }
            let (row, column) = &changed;
            let is_price = !matches!(*column, MODEL | ALIAS);
            if is_price && !prices::is_price_edit(&input.last, &value) {
                let last = input.last.clone();
                state.update(cx, |state, cx| state.set_value(last, window, cx));
                return;
            }
            input.last.clone_from(&value);
            this.edit(row, column, value, cx);
        });
        let input = CellInput {
            state: state.clone(),
            last: value.to_owned(),
            _events: events,
        };
        self.inputs.insert(key, input);
        state
    }

    pub(super) fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = format!("new:{}", self.next_row);
        self.next_row += 1;
        let state = self.input(&id, MODEL, "", copy::MODEL_ID, window, cx);
        state.update(cx, |state, cx| state.focus(window, cx));
        self.update(
            Draft {
                id,
                is_new: true,
                ..Draft::default()
            },
            cx,
        );
    }

    /// The button at the end of a row: takes a new one away, else asks for automatic prices.
    fn turn_row(&mut self, mut row: Draft, cx: &mut Context<Self>) {
        if row.is_new {
            self.drafts.retain(|draft| draft.id != row.id);
            self.inputs.retain(|(id, _), _| *id != row.id);
            cx.notify();
        } else {
            row.is_removed = !row.is_removed;
            self.update(row, cx);
        }
    }

    /// Saves on every chosen server, or again on those that failed.
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.is_pending() {
            return;
        }
        let targets = self.targets(cx);
        let failed = self.failed();
        let (drafts, destinations) = match self.attempt.take() {
            Some(attempt) if !failed.is_empty() => (attempt.drafts, failed),
            _ => {
                let chosen = self.chosen(targets.clone());
                let destinations = chosen.into_iter().map(|it| (it.id, it.label)).collect();
                (self.staged(), destinations)
            }
        };
        if drafts.is_empty() || destinations.is_empty() {
            return;
        }
        let mut outcomes = HashMap::new();
        for (id, _) in &destinations {
            let outcome = match targets.iter().find(|target| target.id == *id) {
                None => Outcome::Failed(copy::ENVIRONMENT_REMOVED.to_owned()),
                Some(target) => self.send(target, &drafts, cx),
            };
            outcomes.insert(id.clone(), outcome);
        }
        self.attempt = Some(Attempt {
            drafts,
            destinations,
            outcomes,
        });
        self.finish(cx);
    }

    fn send(&self, target: &Target, drafts: &[Draft], cx: &mut Context<Self>) -> Outcome {
        let plan = Plan::new(target, drafts);
        if let Some(reason) = target.unavailable {
            return Outcome::Failed(reason.to_owned());
        }
        if let Some(error) = plan.errors.values().next() {
            return Outcome::Failed(error.clone());
        }
        if !plan.aliases.is_empty() && target.aliases.is_none() {
            return Outcome::Failed(copy::UPDATE_SERVER.to_owned());
        }
        let Some(patch) = plan.patch() else {
            return Outcome::Saved;
        };
        let (id, server) = (target.id.clone(), target.id.clone());
        live::run(
            cx,
            move |data| async move {
                data.call(
                    Some(&server),
                    "server.updateSettings",
                    json!({ "patch": patch }),
                )
                .await
            },
            move |this, result, cx| {
                let Some(attempt) = &mut this.attempt else {
                    return;
                };
                let outcome = match result {
                    Ok(_) => Outcome::Saved,
                    Err(_) => Outcome::Failed(copy::NOT_SAVED.to_owned()),
                };
                attempt.outcomes.insert(id, outcome);
                this.finish(cx);
            },
        );
        Outcome::Saving
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        if !self.is_pending() && self.failed().is_empty() {
            self.drafts.clear();
            self.inputs.clear();
        }
        cx.notify();
    }

    fn choose(&mut self, id: Option<&str>, targets: &[Target], cx: &mut Context<Self>) {
        let all: BTreeSet<String> = targets.iter().map(|target| target.id.clone()).collect();
        self.selected = match id {
            None if self.selected.is_none() => Some(BTreeSet::new()),
            None => None,
            Some(id) => {
                let mut next = self.selected.clone().unwrap_or_else(|| all.clone());
                if !next.remove(id) {
                    next.insert(id.to_owned());
                }
                Some(next).filter(|next| *next != all)
            }
        };
        self.inputs.clear();
        self.attempt = None;
        cx.notify();
    }

    fn destination(chosen: &[Target]) -> String {
        match chosen {
            [only] => only.label.clone(),
            _ => copy::environments(chosen.len()),
        }
    }

    fn picker(&self, targets: &[Target], chosen: &[Target], cx: &mut Context<Self>) -> AnyElement {
        let label = match &self.selected {
            None => copy::ALL_ENVIRONMENTS.to_owned(),
            Some(_) => Self::destination(chosen),
        };
        let (entity, targets) = (cx.entity(), targets.to_vec());
        let selected = self.selected.clone();
        KitButton::new("usage-prices-apply")
            .secondary()
            .outline()
            .small()
            .label(label)
            .accessibility_label(copy::APPLY_TO)
            .dropdown_caret(true)
            .disabled(self.is_pending() || !self.staged().is_empty())
            .dropdown_menu(move |menu, _, _| {
                let pick = |id: Option<String>| {
                    let (entity, targets) = (entity.clone(), targets.clone());
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        entity.update(cx, |this, cx| this.choose(id.as_deref(), &targets, cx));
                    }
                };
                let all = PopupMenuItem::new(copy::ALL_ENVIRONMENTS)
                    .checked(selected.is_none())
                    .on_click(pick(None));
                targets.iter().fold(menu.item(all).separator(), |menu, it| {
                    let is_on = selected.as_ref().is_none_or(|ids| ids.contains(&it.id));
                    let label = match it.unavailable {
                        Some(reason) => format!("{} · {reason}", it.label),
                        None => it.label.clone(),
                    };
                    menu.item(
                        PopupMenuItem::new(label)
                            .checked(is_on)
                            .on_click(pick(Some(it.id.clone()))),
                    )
                })
            })
            .into_any_element()
    }

    fn row(
        &mut self,
        row: &Draft,
        sheet: &Sheet,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Sheet {
            is_locked, theme, ..
        } = *sheet;
        let muted = theme.colors.muted_foreground;
        let name = if row.model.is_empty() {
            copy::NEW_MODEL.to_owned()
        } else {
            row.model.clone()
        };
        let has_error = error.is_some();
        let model = if row.is_new {
            let state = self.input(&row.id, MODEL, &row.model, copy::MODEL_ID, window, cx);
            InputField::new(format!("{}-model", row.id), state)
                .size(InputSize::Compact)
                .invalid(has_error)
                .disabled(is_locked)
                .aria_label(copy::NEW_MODEL_ID)
                .into_any_element()
        } else {
            div()
                .when(row.is_removed, |it| it.text_color(muted).line_through())
                .child(row.model.clone())
                .into_any_element()
        };
        let line = cells().child(
            div()
                .w(relative(0.22))
                .min_w_0()
                .p_2()
                .child(model)
                .children(error.map(|error| {
                    div()
                        .mt_1()
                        .text_xs()
                        .text_color(theme.colors.destructive)
                        .child(error)
                })),
        );
        let line = if row.is_removed {
            line.child(
                div()
                    .flex_1()
                    .p_2()
                    .text_color(muted)
                    .child(copy::AFTER_SAVING),
            )
        } else {
            self.edited_cells(line, row, &name, sheet, window, cx)
        };
        let (icon, label) = match (row.is_new, row.is_removed) {
            (true, _) => (IconName::X, copy::REMOVE_ROW),
            (false, true) => (IconName::RotateCcw, copy::UNDO_RESET),
            (false, false) => (IconName::RotateCcw, copy::RESET_TO_AUTOMATIC),
        };
        let turned = row.clone();
        line.child(
            div().w_10().flex_none().p_2().child(
                IconButton::new(format!("{}-turn", row.id), icon)
                    .label(format!("{label}: {name}"))
                    .tooltip(label)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconXs)
                    .disabled(is_locked)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.turn_row(turned.clone(), cx);
                    })),
            ),
        )
    }

    fn edited_cells(
        &mut self,
        line: Div,
        row: &Draft,
        name: &str,
        sheet: &Sheet,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Sheet {
            chosen,
            is_locked,
            theme,
        } = *sheet;
        let stored = alias_cell(chosen, &row.model);
        let placeholder = if row.is_new {
            copy::OPTIONAL
        } else {
            stored.placeholder
        };
        let alias = row.alias.clone().unwrap_or(stored.value);
        let state = self.input(&row.id, ALIAS, &alias, placeholder, window, cx);
        let line = line.child(
            div().w(relative(0.18)).min_w_0().p_2().child(
                InputField::new(format!("{}-alias", row.id), state)
                    .size(InputSize::Compact)
                    .disabled(is_locked)
                    .aria_label(copy::map_model(name)),
            ),
        );
        if !alias.trim().is_empty() {
            return line.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .p_2()
                    .text_color(theme.colors.muted_foreground)
                    .child(copy::counted_as(alias.trim())),
            );
        }
        let mut line = line;
        for field in &FIELDS {
            let cell = new_or_stored(row, chosen, field);
            let value = row.values.get(field.key).cloned().unwrap_or(cell.value);
            let state = self.input(&row.id, field.key, &value, cell.placeholder, window, cx);
            line = line.child(
                div().flex_1().min_w_0().p_2().child(
                    InputField::new(format!("{}-{}", row.id, field.key), state)
                        .size(InputSize::Compact)
                        .font(InputFont::Mono)
                        .disabled(is_locked)
                        .aria_label(copy::field_price(field.label, name)),
                ),
            );
        }
        line
    }

    fn table(
        &mut self,
        chosen: &[Target],
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_locked = self.is_pending() || !self.failed().is_empty();
        let errors = prices::errors(chosen, &self.staged(), self.attempt.is_some());
        let head = |label: &'static str| {
            div()
                .p_2()
                .min_w_0()
                .font_weight(FontWeight::MEDIUM)
                .child(label)
        };
        let header = cells()
            .h_10()
            .child(head(copy::MODEL_ID).w(relative(0.22)))
            .child(head(copy::MAP_TO).w(relative(0.18)))
            .children(FIELDS.iter().map(|field| head(field.label).flex_1()))
            .child(
                div().w_10().flex_none().p_2().child(
                    IconButton::new("usage-price-add", IconName::Plus)
                        .label(copy::ADD_PRICE)
                        .tooltip(copy::ADD_PRICE)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconXs)
                        .disabled(is_locked)
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.add_row(window, cx);
                        })),
                ),
            );
        let rows = self.rows(chosen);
        let line = theme.colors.border;
        let mut table = div()
            .flex()
            .flex_col()
            .w_full()
            .text_xs()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(line)
            .child(header);
        if rows.is_empty() {
            let is_unknown = chosen.iter().any(|target| target.prices.is_none());
            return table.child(
                div()
                    .border_t_1()
                    .border_color(line)
                    .py_8()
                    .text_center()
                    .text_color(theme.colors.muted_foreground)
                    .child(if is_unknown {
                        copy::SOME_UNAVAILABLE
                    } else {
                        copy::NO_PRICES
                    }),
            );
        }
        let sheet = Sheet {
            chosen,
            is_locked,
            theme,
        };
        for row in rows {
            let error = errors.get(&row.id).filter(|error| {
                !row.awaits_price() || matches!(error.as_str(), copy::ENTER_MODEL | copy::HAS_ROW)
            });
            let error = error.cloned();
            table = table.child(
                self.row(&row, &sheet, error, window, cx)
                    .border_t_1()
                    .border_color(line),
            );
        }
        table
    }

    fn outcomes(&self, theme: &Theme) -> Option<Div> {
        let attempt = self.attempt.as_ref()?;
        let lines = attempt.destinations.iter().filter_map(|(id, label)| {
            let outcome = attempt.outcomes.get(id)?;
            let (text, color) = match outcome {
                Outcome::Saving => (copy::SAVING.to_owned(), theme.colors.muted_foreground),
                Outcome::Saved => (copy::SAVED.to_owned(), theme.colors.muted_foreground),
                Outcome::Failed(error) => (copy::not_saved(error), theme.colors.destructive),
            };
            Some(
                div()
                    .flex()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .truncate()
                            .text_color(theme.colors.muted_foreground)
                            .child(label.clone()),
                    )
                    .child(div().text_color(color).child(text)),
            )
        });
        Some(div().flex().flex_col().gap_1().text_xs().children(lines))
    }

    fn footer(&self, chosen: &[Target], theme: &Theme, cx: &mut Context<Self>) -> Div {
        let is_pending = self.is_pending();
        let has_failed = !self.failed().is_empty();
        let staged = self.staged();
        let has_changes = !staged.is_empty();
        let can_save = has_failed
            || (has_changes
                && !chosen.is_empty()
                && prices::errors(chosen, &staged, self.attempt.is_some()).is_empty());
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .when(has_changes, |it| {
                        it.child(copy::changes_apply_to(&Self::destination(chosen)))
                    }),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .when(has_changes, |it| {
                        it.child(
                            Button::new("usage-prices-discard")
                                .label(if has_failed {
                                    copy::DISCARD_PENDING
                                } else {
                                    copy::DISCARD
                                })
                                .variant(ButtonVariant::Ghost)
                                .disabled(is_pending)
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.discard(cx)),
                                ),
                        )
                    })
                    .child(
                        Button::new("usage-prices-save")
                            .label(if is_pending {
                                copy::SAVING
                            } else if has_failed {
                                copy::RETRY
                            } else {
                                copy::SAVE
                            })
                            .disabled(is_pending || !can_save)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
                    ),
            )
    }
}

fn cells() -> Div {
    div().flex().items_center().w_full()
}

/// A new row has no saved price, so its hints are those of an empty form.
fn new_or_stored(row: &Draft, chosen: &[Target], field: &Field) -> Cell {
    if !row.is_new {
        return price_cell(chosen, &row.model, field);
    }
    Cell {
        value: String::new(),
        placeholder: if field.is_optional {
            copy::INPUT_RATE
        } else {
            copy::ZERO
        },
    }
}

impl Render for PriceDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let targets = self.targets(cx);
        // Fields keep what they were made with, so new prices from a server need new fields.
        if self.seen != targets {
            if self.drafts.is_empty() {
                self.inputs.clear();
            }
            self.seen.clone_from(&targets);
        }
        let chosen = self.chosen(targets.clone());
        let muted = theme.colors.muted_foreground;
        let top = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(copy::APPLY_TO)
                    .child(self.picker(&targets, &chosen, cx)),
            )
            .child(div().text_xs().text_color(muted).child(copy::UNIT));
        let mut body = div()
            .id("usage-prices-body")
            .flex()
            .flex_col()
            .gap_4()
            .px_6()
            .pb_6()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(top);
        if chosen.is_empty() {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(if targets.is_empty() {
                        copy::CONNECT_FOR_PRICES
                    } else {
                        copy::SELECT_ENVIRONMENT
                    }),
            );
        } else {
            let note = if chosen.len() > 1 {
                format!("{} {}", copy::PRICES_NOTE, copy::MIXED_NOTE)
            } else {
                copy::PRICES_NOTE.to_owned()
            };
            body = body
                .child(self.table(&chosen, &theme, window, cx))
                .child(div().text_xs().text_color(muted).child(note));
        }
        let this = cx.entity();
        Dialog::new("usage-prices")
            .open(true)
            .variant(DialogVariant::Wide)
            .title(copy::PRICES_TITLE)
            .description(copy::PRICES_DESCRIPTION)
            .child(body.children(self.outcomes(&theme)))
            .footer(self.footer(&chosen, &theme, cx))
            .on_open_change(move |is_open, _, cx| {
                this.update(cx, |this, cx| {
                    if !is_open && !this.is_pending() {
                        cx.emit(DismissEvent);
                    }
                });
            })
    }
}

#[cfg(test)]
impl PriceDialog {
    pub fn has_row(&self, model: &str) -> bool {
        self.drafts.iter().any(|draft| draft.model == model)
    }
}
