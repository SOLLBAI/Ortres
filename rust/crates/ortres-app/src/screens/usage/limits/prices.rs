//! The rules of own model prices: `usagePriceForm.ts` and `usagePriceTable.ts`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::strings as copy;

pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub is_optional: bool,
}

pub const FIELDS: [Field; 4] = [
    Field {
        key: "inputCostPerMillionTokens",
        label: "Input",
        is_optional: false,
    },
    Field {
        key: "outputCostPerMillionTokens",
        label: "Output",
        is_optional: false,
    },
    Field {
        key: "cacheReadCostPerMillionTokens",
        label: "Cache read",
        is_optional: true,
    },
    Field {
        key: "cacheWriteCostPerMillionTokens",
        label: "Cache write",
        is_optional: true,
    },
];

/// One server the prices can be saved on.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub id: String,
    pub label: String,
    /// `None` while unknown.
    pub prices: Option<Map<String, Value>>,
    /// `None` on a server that cannot map models.
    pub aliases: Option<BTreeMap<String, String>>,
    pub unavailable: Option<&'static str>,
}

impl Target {
    pub fn read(
        id: &str,
        label: &str,
        config: Option<&Value>,
        unavailable: Option<&'static str>,
    ) -> Self {
        let settings = config.map(|config| &config["settings"]);
        let can_map = config.is_some_and(|config| {
            config["environment"]["capabilities"]["usageModelAliases"] == json!(true)
        });
        let aliases = settings
            .filter(|_| can_map)
            .and_then(|settings| settings["usageModelAliases"].as_object());
        Self {
            id: id.to_owned(),
            label: label.to_owned(),
            prices: settings.and_then(|it| it["usagePriceOverrides"].as_object().cloned()),
            aliases: aliases.map(|aliases| {
                aliases
                    .iter()
                    .filter_map(|(model, to)| Some((model.clone(), to.as_str()?.to_owned())))
                    .collect()
            }),
            unavailable: unavailable.or(settings.is_none().then_some(copy::PRICES_NOT_LOADED)),
        }
    }

    fn price(&self, model: &str) -> Option<&Value> {
        self.prices.as_ref()?.get(model)
    }

    fn alias(&self, model: &str) -> Option<&str> {
        self.aliases.as_ref()?.get(model).map(String::as_str)
    }

    fn stored(&self, model: &str, field: &Field) -> String {
        let price = self.price(model).map(|price| &price[field.key]);
        price.map(number).unwrap_or_default()
    }
}

/// Whole numbers without the point JSON may give them, as JavaScript prints them.
fn number(value: &Value) -> String {
    match value.as_f64() {
        Some(value) => value.to_string(),
        None => String::new(),
    }
}

/// The edits of one row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub id: String,
    pub model: String,
    pub is_new: bool,
    /// Edited prices by the key of their field.
    pub values: BTreeMap<&'static str, String>,
    /// The edited model to map to; blank removes the mapping.
    pub alias: Option<String>,
    pub is_removed: bool,
}

impl Draft {
    /// A stored row without edits.
    pub fn of(model: &str) -> Self {
        Self {
            id: format!("model:{model}"),
            model: model.to_owned(),
            ..Self::default()
        }
    }

    fn has_no_price(&self) -> bool {
        self.values.values().all(|value| value.trim().is_empty())
    }

    fn has_no_alias(&self) -> bool {
        self.alias.as_deref().unwrap_or_default().trim().is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.is_new && self.model.trim().is_empty() && self.has_no_alias() && self.has_no_price()
    }

    pub fn is_untouched(&self) -> bool {
        !self.is_new && !self.is_removed && self.values.is_empty() && self.alias.is_none()
    }

    /// A new row blocks saving without a word until a price or mapping is typed.
    pub fn awaits_price(&self) -> bool {
        self.is_new && self.has_no_alias() && self.has_no_price()
    }
}

/// What a cell shows before it is edited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub value: String,
    pub placeholder: &'static str,
}

impl Cell {
    fn hint(placeholder: &'static str) -> Self {
        Self {
            value: String::new(),
            placeholder,
        }
    }

    /// Whether typing `value` puts a stored cell back to what is saved.
    pub fn is_saved(&self, value: &str) -> bool {
        !matches!(self.placeholder, copy::MIXED | copy::UNAVAILABLE) && self.value == value
    }
}

pub fn alias_cell(targets: &[Target], model: &str) -> Cell {
    if targets.iter().any(|target| target.aliases.is_none()) {
        return Cell::hint(copy::UNAVAILABLE);
    }
    let mut values = targets
        .iter()
        .map(|target| target.alias(model).unwrap_or_default());
    let first = values.next().unwrap_or_default();
    if values.any(|value| value != first) {
        return Cell::hint(copy::MIXED);
    }
    Cell {
        value: first.to_owned(),
        placeholder: copy::NONE,
    }
}

pub fn price_cell(targets: &[Target], model: &str, field: &Field) -> Cell {
    if targets.iter().any(|target| target.prices.is_none()) {
        return Cell::hint(copy::UNAVAILABLE);
    }
    let mut values = targets
        .iter()
        .map(|target| target.price(model).map(|_| target.stored(model, field)));
    let first = values.next().flatten();
    if values.any(|value| value != first) {
        return Cell::hint(copy::MIXED);
    }
    match first {
        None => Cell::hint(copy::AUTOMATIC),
        Some(value) => Cell {
            value,
            placeholder: if field.is_optional {
                copy::INPUT_RATE
            } else {
                copy::ZERO
            },
        },
    }
}

/// The models `targets` have prices or mappings for.
pub fn custom_models(targets: &[Target]) -> BTreeSet<String> {
    let prices = targets
        .iter()
        .flat_map(|target| target.prices.iter().flat_map(Map::keys));
    let aliases = targets
        .iter()
        .flat_map(|target| target.aliases.iter().flat_map(BTreeMap::keys));
    prices.chain(aliases).cloned().collect()
}

/// `isUsagePriceEdit`: a number that is still being typed, or any deletion.
pub fn is_price_edit(previous: &str, next: &str) -> bool {
    let typed = next.trim().to_ascii_lowercase();
    let is_decimal = |text: &str| {
        text.chars().filter(|c| matches!(c, '.' | ',')).count() <= 1
            && text
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | ','))
    };
    let is_number = match typed.split_once('e') {
        None => is_decimal(&typed),
        Some((digits, power)) => {
            let power = power.strip_prefix(['+', '-']).unwrap_or(power);
            digits.contains(|c: char| c.is_ascii_digit())
                && is_decimal(digits)
                && power.chars().all(|c| c.is_ascii_digit())
        }
    };
    if is_number {
        return true;
    }
    let (before, after): (Vec<char>, Vec<char>) =
        (previous.chars().collect(), next.chars().collect());
    if after.len() >= before.len() {
        return false;
    }
    let same = before
        .iter()
        .zip(&after)
        .take_while(|(left, right)| left == right)
        .count();
    before.ends_with(&after[same..])
}

/// A price as typed. `None` when it is no number from zero up.
fn parse_price(text: &str) -> Option<f64> {
    let text = text.replacen(',', ".", 1);
    let is_plain = text
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'));
    let value: f64 = text
        .parse()
        .ok()
        .filter(|_| is_plain && !text.starts_with(['+', '-']))?;
    value.is_finite().then_some(value)
}

/// What saving `drafts` changes on one server, as a `ServerSettingsPatch`, and what is wrong with
/// them by the id of their row.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// `null` removes a price.
    pub prices: Map<String, Value>,
    pub aliases: Map<String, Value>,
    pub errors: HashMap<String, String>,
}

impl Plan {
    pub fn patch(&self) -> Option<Value> {
        let mut patch = Map::new();
        if !self.prices.is_empty() {
            patch.insert("usagePriceOverrides".to_owned(), json!(self.prices));
        }
        if !self.aliases.is_empty() {
            patch.insert("usageModelAliases".to_owned(), json!(self.aliases));
        }
        (!patch.is_empty()).then(|| Value::Object(patch))
    }

    /// `usagePriceTableChanges`
    pub fn new(target: &Target, drafts: &[Draft]) -> Self {
        let mut plan = Self::default();
        for draft in drafts.iter().filter(|draft| !draft.is_empty()) {
            if let Err(error) = plan.add(target, draft) {
                plan.errors.insert(draft.id.clone(), error);
            }
        }
        plan.refuse_cycles(target, drafts);
        plan
    }

    fn add(&mut self, target: &Target, draft: &Draft) -> Result<(), String> {
        let model = draft.model.trim();
        let current = target.alias(model);
        if draft.is_removed {
            if target.price(model).is_some() {
                self.prices.insert(model.to_owned(), Value::Null);
            }
            if current.is_some() {
                self.aliases.insert(model.to_owned(), Value::Null);
            }
            return Ok(());
        }
        let alias = draft.alias.as_deref().or(current).unwrap_or_default();
        let alias = alias.trim();
        if !alias.is_empty() {
            if draft.alias.is_none() && !draft.values.is_empty() {
                return Err(copy::already_mapped(&target.label));
            }
            if model.is_empty() {
                return Err(copy::ENTER_MODEL.to_owned());
            }
            if alias == model {
                return Err(copy::DIFFERENT_MODEL.to_owned());
            }
            if Some(alias) != current {
                self.aliases.insert(model.to_owned(), json!(alias));
            }
            if target.price(model).is_some() {
                self.prices.insert(model.to_owned(), Value::Null);
            }
            return Ok(());
        }
        if current.is_some() {
            self.aliases.insert(model.to_owned(), Value::Null);
            if target.price(model).is_none() && draft.has_no_price() {
                return Ok(());
            }
        }
        self.add_price(target, draft, model)
    }

    fn add_price(&mut self, target: &Target, draft: &Draft, model: &str) -> Result<(), String> {
        if model.is_empty() {
            return Err(copy::ENTER_MODEL.to_owned());
        }
        let mut price = Map::new();
        let mut is_changed = false;
        let mut has_wrong = false;
        for field in &FIELDS {
            let stored = target.stored(model, field);
            let typed = draft.values.get(field.key).unwrap_or(&stored).trim();
            if typed.is_empty() {
                if !field.is_optional {
                    return Err(copy::required(field.label, &target.label));
                }
                is_changed |= !stored.is_empty();
                continue;
            }
            match parse_price(typed) {
                Some(value) => {
                    is_changed |= value.to_string() != stored;
                    price.insert(field.key.to_owned(), json!(value));
                }
                None => has_wrong = true,
            }
        }
        if has_wrong {
            return Err(copy::NON_NEGATIVE.to_owned());
        }
        if is_changed {
            self.prices.insert(model.to_owned(), Value::Object(price));
        }
        Ok(())
    }

    /// Looks at the mappings after the save, so one save can turn a mapping around.
    fn refuse_cycles(&mut self, target: &Target, drafts: &[Draft]) {
        let mut aliases = target.aliases.clone().unwrap_or_default();
        for (model, alias) in &self.aliases {
            match alias.as_str() {
                Some(alias) => aliases.insert(model.clone(), alias.to_owned()),
                None => aliases.remove(model),
            };
        }
        for draft in drafts {
            if draft.is_removed || self.errors.contains_key(&draft.id) {
                continue;
            }
            let mut model = draft.model.trim();
            let mut seen = HashSet::new();
            while let Some(next) = aliases.get(model) {
                if !seen.insert(model) {
                    self.errors
                        .insert(draft.id.clone(), copy::cycle(&target.label));
                    break;
                }
                model = next;
            }
        }
    }
}

/// `usagePriceTableErrors`, with what the rows alone show to be wrong.
pub fn errors(targets: &[Target], drafts: &[Draft], is_retry: bool) -> HashMap<String, String> {
    let mut errors: HashMap<String, String> = targets
        .iter()
        .filter(|target| target.unavailable.is_none() && target.prices.is_some())
        .flat_map(|target| Plan::new(target, drafts).errors)
        .collect();
    let custom = custom_models(targets);
    for draft in drafts
        .iter()
        .filter(|draft| draft.is_new && !draft.is_empty())
    {
        let model = draft.model.trim();
        let is_taken = !is_retry
            && (custom.contains(model)
                || drafts
                    .iter()
                    .any(|other| other.id != draft.id && other.model.trim() == model));
        if model.is_empty() {
            errors.insert(draft.id.clone(), copy::ENTER_MODEL.to_owned());
        } else if is_taken {
            errors.insert(draft.id.clone(), copy::HAS_ROW.to_owned());
        }
    }
    errors
}
