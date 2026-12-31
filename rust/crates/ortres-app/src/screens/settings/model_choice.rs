//! A select of the models the server offers, with the options of the chosen one beside it:
//! `ProviderModelPicker.tsx` and `TraitsPicker.tsx` in a settings row.

use gpui_kit::*;
use serde_json::{Value, json};

use super::connected::{flag, list, text};
use super::fields::Page;
use crate::screens::thread::composer::model::catalog::{find_model, models};
use crate::screens::thread::composer::model::options::{Control, controls, with_option};
use crate::ui::{Choice, Select, SelectOption, SelectSize, Switch};

const DEFAULT: &str = "Default";

/// The provider and model of a selection as one value of a select.
fn joined(instance: &str, slug: &str) -> String {
    format!("{instance}\n{slug}")
}

fn of_selection(selection: &Value) -> Option<(&str, &str)> {
    text(selection, "instanceId").zip(text(selection, "model"))
}

/// The models that can be chosen, and the one that is, even if it no longer can.
pub fn offered(
    config: &Value,
    selection: Option<&Value>,
    writes_text: bool,
) -> Vec<(String, String)> {
    let chosen = selection.and_then(of_selection);
    let refuses = |instance: &str| {
        writes_text
            && list(config, "providers").iter().any(|provider| {
                text(provider, "instanceId") == Some(instance)
                    && flag(provider, "supportsTextGeneration") == Some(false)
            })
    };
    let preferences = &config["settings"]["providerModelPreferences"];
    let is_hidden = |instance: &str, slug: &str| {
        list(&preferences[instance], "hiddenModels")
            .iter()
            .any(|hidden| hidden == slug)
    };
    let mut offered: Vec<(String, String)> = models(config)
        .into_iter()
        .filter(|model| {
            let (instance, slug) = (model.instance_id.as_str(), model.slug.as_str());
            chosen == Some((instance, slug))
                || (model.unavailable.is_none()
                    && !model.is_legacy
                    && !refuses(instance)
                    && !is_hidden(instance, slug))
        })
        .map(|model| {
            let provider = &model.searchable.provider_display_name;
            (
                joined(&model.instance_id, &model.slug),
                format!("{provider} · {}", model.label),
            )
        })
        .collect();
    if let Some((instance, slug)) = chosen {
        let value = joined(instance, slug);
        if !offered.iter().any(|(it, _)| *it == value) {
            offered.push((value, format!("{instance} · {slug}")));
        }
    }
    offered
}

/// `pickModelSelection`: another model starts without options.
fn picked(value: &str) -> Value {
    value.split_once('\n').map_or(
        Value::Null,
        |(instance, slug)| json!({ "instanceId": instance, "model": slug }),
    )
}

pub struct ModelChoice<'a, P> {
    pub key: &'static str,
    pub label: &'static str,
    pub config: &'a Value,
    pub selection: Option<Value>,
    /// The name of having no model, where that is a choice.
    pub none: Option<&'static str>,
    pub writes_text: bool,
    pub is_locked: bool,
    pub commit: fn(&mut P, Value, &mut Context<P>),
}

impl<P: Page> ModelChoice<'_, P> {
    pub fn draw(self, page: &mut P, window: &mut Window, cx: &mut Context<P>) -> Div {
        let Self {
            key,
            label,
            config,
            selection,
            none,
            writes_text,
            is_locked,
            commit,
        } = self;
        let options: Vec<SelectOption> = none
            .map(|none| SelectOption::new("", none))
            .into_iter()
            .chain(
                offered(config, selection.as_ref(), writes_text)
                    .into_iter()
                    .map(|(value, label)| SelectOption::new(value, label)),
            )
            .collect();
        let chosen = selection.as_ref().and_then(of_selection);
        let value = chosen.map_or(String::new(), |(instance, slug)| joined(instance, slug));
        let state = page.form().select(
            key,
            options,
            &value,
            window,
            cx,
            move |page, value, _, cx| {
                commit(page, picked(&value), cx);
            },
        );
        let model = chosen.and_then(|(instance, slug)| find_model(config, instance, slug));
        let traits = match (model, &selection) {
            (Some(model), Some(selection)) => controls(model, selection),
            _ => Vec::new(),
        };
        let screen = cx.weak_entity();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2()
            .child(
                div().w(px(240.)).child(
                    Select::new(key, state)
                        .size(SelectSize::Sm)
                        .disabled(is_locked)
                        .aria_label(label),
                ),
            )
            .children(traits.iter().map(|control| {
                let (all, selection, id) = (
                    traits.clone(),
                    selection.clone().unwrap_or_default(),
                    control.id.clone(),
                );
                let screen = screen.clone();
                trait_control(key, control, is_locked, move |value, cx| {
                    let next = with_option(&selection, &all, &id, value);
                    let _ = screen.update(cx, |page, cx| commit(page, next, cx));
                })
            }))
    }
}

fn trait_control(
    key: &str,
    control: &Control,
    is_locked: bool,
    change: impl Fn(Value, &mut App) + 'static,
) -> AnyElement {
    let id = format!("{key}-{}", control.id);
    if control.is_switch() {
        return div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .child(control.label.clone())
            .child(
                Switch::new(id)
                    .checked(control.is_on())
                    .disabled(is_locked)
                    .aria_label(control.label.clone())
                    .on_change(move |checked, _, cx| change(json!(checked), cx)),
            )
            .into_any_element();
    }
    let level = control.current_level().map(|at| &control.levels[at]);
    let mut choice = Choice::new(
        id,
        level.map_or(DEFAULT.to_owned(), |level| level.id.clone()),
    )
    .disabled(is_locked)
    .aria_label(control.label.clone())
    .on_pick(move |value, _, cx| change(json!(value.as_ref()), cx));
    for level in &control.levels {
        choice = choice.option(level.id.clone(), level.label.clone());
    }
    choice.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    fn config() -> Value {
        let provider = |id: &str, name: &str, writes: bool, models: Value| {
            json!({
                "instanceId": id, "driver": id, "displayName": name, "enabled": true,
                "installed": true, "status": "ready", "supportsTextGeneration": writes,
                "models": models,
            })
        };
        json!({
            "providers": [
                provider("codex", "Codex", true, json!([
                    { "slug": "one", "name": "One" },
                    { "slug": "two", "name": "Two" },
                ])),
                provider("kiro", "Kiro", false, json!([{ "slug": "three", "name": "Three" }])),
            ],
            "settings": { "providerModelPreferences": { "codex": { "hiddenModels": ["two"] } } },
        })
    }

    fn labels(selection: Option<Value>, writes_text: bool) -> Vec<String> {
        offered(&config(), selection.as_ref(), writes_text)
            .into_iter()
            .map(|(_, label)| label)
            .collect()
    }

    #[test]
    fn hides_what_cannot_be_chosen_but_keeps_what_is_chosen() {
        assert_eq!(labels(None, false), ["Codex · One", "Kiro · Three"]);
        assert_eq!(labels(None, true), ["Codex · One"]);
        let hidden = json!({ "instanceId": "codex", "model": "two" });
        assert_eq!(labels(Some(hidden), true), ["Codex · One", "Codex · Two"]);
        let gone = json!({ "instanceId": "old", "model": "x" });
        assert_eq!(labels(Some(gone), true), ["Codex · One", "old · x"]);
    }

    #[test]
    fn a_picked_value_names_the_provider_and_the_model() {
        let value = joined("codex", "org/two");
        assert_eq!(
            picked(&value),
            json!({ "instanceId": "codex", "model": "org/two" })
        );
        assert_eq!(picked(""), Value::Null);
    }
}
