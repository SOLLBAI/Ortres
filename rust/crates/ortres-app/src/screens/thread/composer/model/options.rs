//! The options of a model, such as its effort, from `packages/shared/src/model.ts` and
//! `packages/client-runtime/src/modelTraits.ts`.

use ortres_client::provider_skills::text;
use serde_json::{Value, json};

use super::catalog::is_true;

/// `DEFAULT_VARIANT_CHOICE_ID`
const DEFAULT_VARIANT: &str = "t3:default";

#[derive(Debug, Clone, PartialEq)]
pub struct Level {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Control {
    pub id: String,
    pub label: String,
    /// Empty for a switch.
    pub levels: Vec<Level>,
    pub is_reasoning: bool,
    /// A level's id, or whether the switch is on. `None` while the provider decides.
    pub value: Option<Value>,
}

impl Control {
    pub fn is_switch(&self) -> bool {
        self.levels.is_empty()
    }

    pub fn current_level(&self) -> Option<usize> {
        let value = self.value.as_ref()?.as_str()?;
        self.levels.iter().position(|level| level.id == value)
    }

    /// `getProviderOptionCurrentLabel`
    pub fn current(&self) -> Option<&str> {
        Some(&self.levels[self.current_level()?].label)
    }

    pub fn is_on(&self) -> bool {
        self.value == Some(Value::Bool(true))
    }

    /// Whether it stands in the footer of the picker instead of the column.
    pub fn is_speed(&self) -> bool {
        matches!(&*self.id, "serviceTier" | "fastMode" | "ultracode")
    }
}

/// The effort as bars, filled up to the current level, when Settings asks for them
/// (`resolveEffortGlyph`): one bar per ordinary level, none filled for off. Levels such as Max
/// keep their names, as do ladders too short or too long to read as bars.
pub fn effort_bars(effort: &Control, preferences: &Value) -> Option<(usize, usize)> {
    const NAMED: [&str; 4] = ["ultracode", "max", "default", "ultra"];
    let current = effort.value.as_ref()?.as_str()?;
    if preferences["effortDisplay"] != "bars" || NAMED.contains(&current) {
        return None;
    }
    let ids = effort.levels.iter().map(|level| level.id.as_str());
    let ids: Vec<&str> = ids.filter(|id| !NAMED.contains(id)).collect();
    let from_off = matches!(ids.first(), Some(&("off" | "none")));
    let count = ids.len() - usize::from(from_off);
    let filled = ids.iter().position(|id| *id == current)? + usize::from(!from_off);
    ((2..=7).contains(&ids.len())).then_some((count, filled))
}

fn stated<'a>(selection: &'a Value, id: &str) -> Option<&'a Value> {
    let options = selection.get("options")?.as_array()?;
    let option = options
        .iter()
        .find(|option| text(option, "id") == Some(id))?;
    option.get("value")
}

/// The controls of `model`, with the values `selection` gives them.
pub fn controls(model: &Value, selection: &Value) -> Vec<Control> {
    let descriptors = model
        .get("capabilities")
        .and_then(|capabilities| capabilities.get("optionDescriptors")?.as_array());
    let descriptors = descriptors.into_iter().flatten();
    descriptors
        .filter_map(|descriptor| control(descriptor, selection))
        .collect()
}

fn control(descriptor: &Value, selection: &Value) -> Option<Control> {
    let id = text(descriptor, "id")?;
    let stated = stated(selection, id);
    let mut levels = Vec::new();
    let value = if text(descriptor, "type") == Some("boolean") {
        let stated = stated.filter(|value| value.is_boolean());
        stated.or_else(|| descriptor.get("currentValue")).cloned()
    } else {
        let injected = descriptor
            .get("promptInjectedValues")
            .and_then(Value::as_array);
        let offered = descriptor
            .get("options")?
            .as_array()?
            .iter()
            .filter(|level| {
                // Plan mode is a mode of the thread, and injected levels are words of the prompt.
                let is_plan = id == "agent" && text(level, "id") == Some("plan");
                let is_injected = injected.is_some_and(|injected| {
                    level.get("id").is_some_and(|id| injected.contains(id))
                });
                !is_plan && !is_injected
            });
        levels = offered
            .filter_map(|level| {
                Some(Level {
                    id: text(level, "id")?.to_owned(),
                    label: text(level, "label")?.to_owned(),
                    description: text(level, "description").map(str::to_owned),
                    is_default: is_true(level, "isDefault"),
                })
            })
            .collect();
        let is_offered = |value: &&Value| {
            levels
                .iter()
                .any(|level| Some(&*level.id) == value.as_str())
        };
        match stated.filter(is_offered) {
            Some(stated) => Some(stated.clone()),
            // Without an explicit variant none is sent, which is the catalog's Default choice.
            None if id == "variant" => {
                let default = levels.iter().any(|level| level.id == DEFAULT_VARIANT);
                default.then(|| json!(DEFAULT_VARIANT))
            }
            None => {
                let current = descriptor.get("currentValue").filter(is_offered).cloned();
                current.or_else(|| {
                    let default = levels.iter().find(|level| level.is_default)?;
                    Some(json!(default.id))
                })
            }
        }
    };
    if levels.is_empty() && text(descriptor, "type") != Some("boolean") {
        return None;
    }
    let is_effort = matches!(
        id,
        "effort" | "reasoningEffort" | "reasoning" | "variant" | "thinking"
    );
    Some(Control {
        id: id.to_owned(),
        label: text(descriptor, "label").unwrap_or(id).to_owned(),
        is_reasoning: is_effort || text(descriptor, "role") == Some("reasoning"),
        levels,
        value,
    })
}

/// `selection` with one option changed. The others are written down as they show, so that a
/// default that changes later does not change the thread.
pub fn with_option(selection: &Value, controls: &[Control], id: &str, value: Value) -> Value {
    let options = controls.iter().filter_map(|control| {
        let value = if control.id == id {
            &value
        } else {
            control.value.as_ref()?
        };
        (value != DEFAULT_VARIANT).then(|| json!({ "id": control.id, "value": value }))
    });
    let mut next = selection.clone();
    next["options"] = Value::Array(options.collect());
    next
}

/// What the button beside the model says, such as "High · Fast".
pub fn summary(controls: &[Control]) -> Option<String> {
    let words = controls.iter().filter_map(|control| {
        if control.is_switch() {
            (control.value == Some(Value::Bool(true))).then(|| match control.id.as_str() {
                "fastMode" => "Fast".to_owned(),
                _ => control.label.clone(),
            })
        } else {
            control.current().map(str::to_owned)
        }
    });
    let words: Vec<String> = words.collect();
    (!words.is_empty()).then(|| words.join(" · "))
}
