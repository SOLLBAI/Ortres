//! What a call of a `preview_*` tool asks of the browser
//! (`apps/server/src/mcp/toolkits/preview/tools.ts`).
//!
//! `None` stands for arguments that Node's schemas would refuse or rewrite: Node words the refusal,
//! or without it the listed schemas and [`refusal`].

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::handlers::Tool;
use crate::mcp::preview_automation_broker::PreviewAutomationOperation as Operation;
use crate::mcp::without_node::invalid_argument;
use crate::preview::sessions_rpc::{VIEWPORT_DIMENSION, VIEWPORT_MAX_AREA, VIEWPORT_PRESET_IDS};

/// `PREVIEW_RECORDING_STOP_TIMEOUT_MS`.
const RECORDING_STOP_TIMEOUT_MS: u64 = 120_000;
const ANY_LENGTH: usize = usize::MAX;
/// `Number.MAX_SAFE_INTEGER`, the bound of `Schema.Int`.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub(super) struct Request {
    pub operation: Operation,
    pub tab_id: Option<String>,
    pub input: Map<String, Value>,
    pub timeout_ms: Option<u64>,
    /// Where `preview_open` goes once its tab is open.
    pub then_target: Option<Value>,
}

/// A field's schema.
#[derive(Clone, Copy)]
enum Kind {
    Bool,
    Finite,
    Int(i64, i64),
    OneOf(&'static [&'static str]),
    /// `Schema.String`.
    Text,
    /// `TrimmedNonEmptyString`, with a maximum length.
    Trimmed(usize),
    Texts,
    /// Strings of a kind, with a maximum count.
    TrimmedTexts(usize),
    Modifiers,
    /// `BrowserNavigationTarget`.
    Target,
    /// Its `environment-port` member.
    PortTarget,
}

type Fields = &'static [(&'static str, Kind)];

const LOCATOR: Kind = Kind::Trimmed(ANY_LENGTH);
const URL: Kind = Kind::Trimmed(2_048);
const TAB: (&str, Kind) = ("tabId", Kind::Trimmed(128));
const TIMEOUT: (&str, Kind) = ("timeoutMs", Kind::Int(1, 60_000));
const BUTTONS: Kind = Kind::OneOf(&["left", "right", "middle"]);

const TARGET_URL: Fields = &[("kind", Kind::OneOf(&["url"])), ("url", URL)];
const TARGET_PORT: Fields = &[
    ("kind", Kind::OneOf(&["environment-port"])),
    ("port", Kind::Int(1, 65_535)),
    ("protocol", Kind::OneOf(&["http", "https"])),
    ("path", Kind::Text),
];

const TAB_ONLY: Fields = &[TAB];
const DIALOG: Fields = &[TAB, ("accept", Kind::Bool), ("promptText", Kind::Text)];
const OPEN: Fields = &[
    TAB,
    ("url", URL),
    ("open", Kind::Bool),
    ("show", Kind::Bool),
    ("reuseExistingTab", Kind::Bool),
    ("profileId", Kind::Trimmed(64)),
    ("target", Kind::PortTarget),
];
const NAVIGATE: Fields = &[
    TAB,
    ("url", URL),
    ("target", Kind::Target),
    (
        "readiness",
        Kind::OneOf(&["load", "domContentLoaded", "none"]),
    ),
    TIMEOUT,
];
const DIMENSION: Kind = Kind::Int(*VIEWPORT_DIMENSION.start(), *VIEWPORT_DIMENSION.end());
const RESIZE: Fields = &[
    TAB,
    ("mode", Kind::OneOf(&["fill", "freeform", "preset"])),
    ("preset", Kind::OneOf(&VIEWPORT_PRESET_IDS)),
    ("width", DIMENSION),
    ("height", DIMENSION),
    ("orientation", Kind::OneOf(&["portrait", "landscape"])),
    TIMEOUT,
];
const APPEARANCE: Fields = &[
    TAB,
    ("colorScheme", Kind::OneOf(&["system", "light", "dark"])),
];
const SNAPSHOT: Fields = &[TAB, ("includeImage", Kind::Bool), ("save", Kind::Bool)];
const EVALUATE: Fields = &[
    TAB,
    ("expression", Kind::Trimmed(64_000)),
    ("awaitPromise", Kind::Bool),
];
const WAIT_FOR: Fields = &[
    TAB,
    ("selector", LOCATOR),
    ("locator", LOCATOR),
    ("text", LOCATOR),
    ("urlIncludes", LOCATOR),
    TIMEOUT,
];

/// `PreviewAutomationActInput`, the one shape of every action.
const ACT: Fields = &[
    (
        "action",
        Kind::OneOf(&[
            "click", "type", "hover", "select", "drag", "upload", "press", "scroll",
        ]),
    ),
    TAB,
    ("locator", LOCATOR),
    ("selector", LOCATOR),
    ("x", Kind::Finite),
    ("y", Kind::Finite),
    ("button", BUTTONS),
    ("clickCount", Kind::Int(-MAX_SAFE_INTEGER, MAX_SAFE_INTEGER)),
    ("text", Kind::Text),
    ("clear", Kind::Bool),
    ("values", Kind::Texts),
    ("source", LOCATOR),
    ("target", LOCATOR),
    ("paths", Kind::Texts),
    ("key", Kind::Text),
    ("modifiers", Kind::Modifiers),
    ("deltaX", Kind::Finite),
    ("deltaY", Kind::Finite),
    ("timeoutMs", Kind::Int(-MAX_SAFE_INTEGER, MAX_SAFE_INTEGER)),
];
const CLICK: Fields = &[
    TAB,
    ("selector", LOCATOR),
    ("locator", LOCATOR),
    ("x", Kind::Finite),
    ("y", Kind::Finite),
    TIMEOUT,
    ("button", BUTTONS),
    ("clickCount", Kind::Int(1, 3)),
];
const HOVER: Fields = &[
    TAB,
    ("selector", LOCATOR),
    ("locator", LOCATOR),
    ("x", Kind::Finite),
    ("y", Kind::Finite),
    TIMEOUT,
];
const SELECT: Fields = &[
    TAB,
    ("selector", LOCATOR),
    ("locator", LOCATOR),
    ("values", Kind::Texts),
    TIMEOUT,
];
const DRAG: Fields = &[TAB, ("source", LOCATOR), ("target", LOCATOR), TIMEOUT];
const UPLOAD: Fields = &[
    TAB,
    ("paths", Kind::TrimmedTexts(20)),
    ("selector", LOCATOR),
    ("locator", LOCATOR),
    TIMEOUT,
];
const TYPE: Fields = &[
    TAB,
    ("text", Kind::Text),
    ("selector", LOCATOR),
    ("locator", LOCATOR),
    ("clear", Kind::Bool),
    TIMEOUT,
];
const PRESS: Fields = &[TAB, ("key", LOCATOR), ("modifiers", Kind::Modifiers)];
const SCROLL: Fields = &[
    TAB,
    ("deltaX", Kind::Finite),
    ("deltaY", Kind::Finite),
    ("selector", LOCATOR),
    ("locator", LOCATOR),
];

fn is_trimmed(value: &Value, max: usize) -> bool {
    value.as_str().is_some_and(|text| {
        !text.is_empty() && js_trim(text) == text && text.encode_utf16().count() <= max
    })
}

fn is_one_of(value: &Value, allowed: &[&str]) -> bool {
    value.as_str().is_some_and(|text| allowed.contains(&text))
}

fn is_int(value: &Value, min: i64, max: i64) -> bool {
    value
        .as_f64()
        .is_some_and(|number| number.fract() == 0.0 && (min as f64..=max as f64).contains(&number))
}

fn all(value: &Value, fits: impl Fn(&Value) -> bool) -> bool {
    value.as_array().is_some_and(|items| items.iter().all(fits))
}

/// Whether `value` has the fields named in `required` and no others than `fields`.
fn is_struct(value: &Value, fields: Fields, required: &[&str]) -> bool {
    value.as_object().is_some_and(|object| {
        required.iter().all(|key| object.contains_key(*key)) && only(object, fields)
    })
}

impl Kind {
    fn takes(self, value: &Value) -> bool {
        match self {
            Self::Bool => value.is_boolean(),
            Self::Finite => value.is_number(),
            Self::Int(min, max) => is_int(value, min, max),
            Self::OneOf(allowed) => is_one_of(value, allowed),
            Self::Text => value.is_string(),
            Self::Trimmed(max) => is_trimmed(value, max),
            Self::Texts => all(value, Value::is_string),
            Self::TrimmedTexts(max) => {
                value.as_array().is_some_and(|texts| texts.len() <= max)
                    && all(value, |text| is_trimmed(text, ANY_LENGTH))
            }
            Self::Modifiers => all(value, |modifier| {
                is_one_of(modifier, &["Alt", "Control", "Meta", "Shift"])
            }),
            Self::Target => {
                is_struct(value, TARGET_URL, &["kind", "url"])
                    || is_struct(value, TARGET_PORT, &["kind", "port"])
            }
            Self::PortTarget => is_struct(value, TARGET_PORT, &["kind", "port"]),
        }
    }
}

/// Whether every argument is one of `fields` and fits it.
fn only(arguments: &Map<String, Value>, fields: Fields) -> bool {
    arguments.iter().all(|(name, value)| {
        let field = fields.iter().find(|(declared, _)| declared == name);
        field.is_some_and(|(_, kind)| kind.takes(value))
    })
}

fn count(arguments: &Map<String, Value>, names: &[&str]) -> usize {
    let given = names.iter().filter(|name| arguments.contains_key(**name));
    given.count()
}

/// `singlePointerTarget`.
fn has_one_pointer_target(input: &Map<String, Value>) -> bool {
    let coordinates = count(input, &["x", "y"]);
    coordinates != 1 && count(input, &["selector", "locator"]) + coordinates / 2 == 1
}

fn is_viewport(input: &Map<String, Value>) -> bool {
    let size = count(input, &["width", "height"]);
    let area = |key: &str| input.get(key).and_then(Value::as_f64).unwrap_or_default();
    match input.get("mode").and_then(Value::as_str) {
        Some("fill") => size == 0 && count(input, &["preset", "orientation"]) == 0,
        Some("freeform") => {
            size == 2
                && count(input, &["preset", "orientation"]) == 0
                && area("width") * area("height") <= VIEWPORT_MAX_AREA as f64
        }
        Some("preset") => size == 0 && input.contains_key("preset"),
        _ => false,
    }
}

/// `decodeActInput`: the action's own fields, checked by its strict schema.
fn act(arguments: &Map<String, Value>) -> Option<(Operation, Map<String, Value>)> {
    if !only(arguments, ACT) {
        return None;
    }
    let action = arguments.get("action")?.as_str()?;
    // The flat schema offers modifiers to every action; decoding would silently drop them.
    if action != "press" && arguments.contains_key("modifiers") {
        return None;
    }
    let targets = count(arguments, &["selector", "locator"]);
    let has = |name: &str| arguments.contains_key(name);
    let (operation, fields, valid) = match action {
        "click" => (Operation::Click, CLICK, has_one_pointer_target(arguments)),
        "hover" => (Operation::Hover, HOVER, has_one_pointer_target(arguments)),
        "type" => (Operation::Type, TYPE, has("text") && targets <= 1),
        "select" => {
            let values = arguments.get("values").and_then(Value::as_array);
            let few = values.is_some_and(|values| values.len() <= 100);
            (Operation::Select, SELECT, few && targets == 1)
        }
        "drag" => (Operation::Drag, DRAG, has("source") && has("target")),
        "upload" => (Operation::Upload, UPLOAD, has("paths") && targets <= 1),
        "press" => (Operation::Press, PRESS, has("key")),
        "scroll" => {
            let moves = has("deltaX") || has("deltaY");
            (Operation::Scroll, SCROLL, moves && targets <= 1)
        }
        _ => return None,
    };
    let input: Map<String, Value> = arguments
        .iter()
        .filter(|(name, _)| fields.iter().any(|(field, _)| field == name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    (valid && only(&input, fields)).then_some((operation, input))
}

/// `normalizePreviewOpenInput`, and the target the tab goes to next.
fn open(mut input: Map<String, Value>) -> Option<(Map<String, Value>, Option<Value>)> {
    let new_tab = input.get("reuseExistingTab") == Some(&json!(false));
    if new_tab && input.contains_key("tabId") {
        return None;
    }
    // Models often pass a dev server as both; the target knows the environment.
    let target = input.shift_remove("target");
    if target.is_some() {
        input.shift_remove("url");
    }
    if let Some(open) = input.get("open").or_else(|| input.get("show")).cloned() {
        input.insert("open".to_owned(), open.clone());
        input.insert("show".to_owned(), open);
    }
    if !input.contains_key("reuseExistingTab") {
        input.insert("reuseExistingTab".to_owned(), json!(true));
    }
    Some((input, target))
}

fn snapshot(arguments: &Map<String, Value>) -> Map<String, Value> {
    let asked = |key: &str| arguments.get(key) == Some(&json!(true));
    let mut input = Map::new();
    if let Some(tab_id) = arguments.get("tabId") {
        input.insert("tabId".to_owned(), tab_id.clone());
    }
    // The saved file is for people, so it keeps the resolution the agent's image is capped below.
    if asked("save") {
        input.insert("fullScreenshot".to_owned(), json!(true));
    }
    if !asked("save") && !asked("includeImage") {
        input.insert("pixelsRequired".to_owned(), json!(false));
    }
    input
}

pub(super) fn decode(tool: Tool, arguments: &Map<String, Value>) -> Option<Request> {
    let has = |name: &str| arguments.contains_key(name);
    let (operation, fields, valid) = match tool {
        Tool::Act => {
            let (operation, input) = act(arguments)?;
            return Some(request(operation, input));
        }
        Tool::Dialog => (Operation::Dialog, DIALOG, has("accept")),
        Tool::Status => (Operation::Status, TAB_ONLY, true),
        Tool::Open => (Operation::Open, OPEN, true),
        Tool::Navigate => {
            let one = count(arguments, &["url", "target"]) == 1;
            (Operation::Navigate, NAVIGATE, one)
        }
        Tool::Resize => (Operation::Resize, RESIZE, is_viewport(arguments)),
        Tool::SetAppearance => (Operation::SetColorScheme, APPEARANCE, has("colorScheme")),
        Tool::Snapshot => (Operation::Snapshot, SNAPSHOT, true),
        Tool::Evaluate => (Operation::Evaluate, EVALUATE, has("expression")),
        Tool::WaitFor => {
            let conditions = count(arguments, &["selector", "locator", "text", "urlIncludes"]);
            let one_target = count(arguments, &["selector", "locator"]) <= 1;
            (Operation::WaitFor, WAIT_FOR, conditions > 0 && one_target)
        }
        Tool::RecordingStart => (Operation::RecordingStart, TAB_ONLY, true),
        Tool::RecordingStop => (Operation::RecordingStop, TAB_ONLY, true),
    };
    if !valid || !only(arguments, fields) {
        return None;
    }
    let mut then_target = None;
    let input = match tool {
        Tool::Open => {
            let (input, target) = open(arguments.clone())?;
            then_target = target;
            input
        }
        Tool::Snapshot => snapshot(arguments),
        _ => arguments.clone(),
    };
    let mut request = request(operation, input);
    request.then_target = then_target;
    if matches!(tool, Tool::RecordingStop) {
        let transfer = ("transferToEnvironment".to_owned(), json!(true));
        request.input.extend([transfer]);
        request.timeout_ms = Some(RECORDING_STOP_TIMEOUT_MS);
    }
    Some(request)
}

fn request(operation: Operation, mut input: Map<String, Value>) -> Request {
    let tab_id = input.shift_remove("tabId");
    let timeout_ms = input.get("timeoutMs").and_then(Value::as_f64);
    Request {
        operation,
        tab_id: tab_id.and_then(|tab_id| tab_id.as_str().map(str::to_owned)),
        timeout_ms: timeout_ms.map(|timeout_ms| timeout_ms as u64),
        input,
        then_target: None,
    }
}

const ONE_TARGET: &str = "Provide exactly one target.";
const NOT_BOTH: &str = "Provide at most one of selector or locator.";

/// Why the filters of `previewAutomation.ts` refuse fields that each fit their own schema.
fn mismatch(kind: &str, input: &Map<String, Value>) -> Option<String> {
    if kind != "press" && input.contains_key("modifiers") && !kind.starts_with("preview_") {
        return Some(format!("{kind} does not take modifiers; only press does."));
    }
    let targets = count(input, &["selector", "locator"]);
    let wrong = match kind {
        "preview_open" => (input.contains_key("tabId")
            && input.get("reuseExistingTab") == Some(&json!(false)))
        .then_some("tabId cannot be combined with reuseExistingTab=false."),
        "preview_navigate" => (count(input, &["url", "target"]) != 1)
            .then_some("Provide exactly one of url or target."),
        "preview_resize" if is_viewport(input) => None,
        "preview_resize" => {
            let size = count(input, &["width", "height"]);
            let others = count(input, &["preset", "orientation"]);
            match input.get("mode").and_then(Value::as_str) {
                _ if size == 1 => Some("Custom dimensions require both width and height."),
                Some("fill") => {
                    Some("Fill mode does not accept a preset, dimensions, or orientation.")
                }
                Some("freeform") if size == 0 || others > 0 => Some(
                    "Freeform mode requires width and height and does not accept a preset or orientation.",
                ),
                Some("freeform") => {
                    return Some(format!(
                        "Custom viewport area must not exceed {VIEWPORT_MAX_AREA} pixels."
                    ));
                }
                Some("preset") => {
                    Some("Preset mode requires a preset and does not accept custom dimensions.")
                }
                _ => None,
            }
        }
        "preview_wait_for" if targets > 1 => Some(NOT_BOTH),
        "preview_wait_for" => (targets + count(input, &["text", "urlIncludes"]) == 0)
            .then_some("Provide at least one wait condition."),
        "click" | "hover" if count(input, &["x", "y"]) == 1 => {
            Some("Coordinates require both x and y.")
        }
        "click" | "hover" => (!has_one_pointer_target(input)).then_some(ONE_TARGET),
        "select" => (targets != 1).then_some("Provide exactly one of selector or locator."),
        "type" | "upload" | "scroll" if targets > 1 => Some(NOT_BOTH),
        "scroll" => {
            (count(input, &["deltaX", "deltaY"]) == 0).then_some("Provide deltaX or deltaY.")
        }
        _ => None,
    };
    wrong.map(str::to_owned)
}

/// What the strict input of an action asks beyond `PreviewAutomationActInput`.
fn action_schema(action: &str) -> Option<Value> {
    let timeout = json!({
        "type": "integer", "minimum": 1, "maximum": 60_000, "x-separate-bounds": true,
    });
    let trimmed = json!({ "type": "string", "pattern": r"^\S[\s\S]*\S$|^\S$|^$" });
    Some(match action {
        "click" => json!({ "type": "object", "properties": {
            "timeoutMs": timeout,
            "clickCount": { "type": "integer", "minimum": 1, "maximum": 3 },
        } }),
        "type" => json!({ "type": "object", "required": ["text"], "properties": {
            "text": {}, "timeoutMs": timeout,
        } }),
        "hover" | "scroll" => json!({ "type": "object", "properties": { "timeoutMs": timeout } }),
        "select" => json!({ "type": "object", "required": ["values"], "properties": {
            "values": { "type": "array", "maxItems": 100 }, "timeoutMs": timeout,
        } }),
        "drag" => json!({ "type": "object", "required": ["source", "target"], "properties": {
            "source": {}, "target": {}, "timeoutMs": timeout,
        } }),
        "upload" => json!({ "type": "object", "required": ["paths"], "properties": {
            "paths": { "type": "array", "maxItems": 20, "items": trimmed }, "timeoutMs": timeout,
        } }),
        "press" => {
            json!({ "type": "object", "required": ["key"], "properties": { "key": trimmed } })
        }
        _ => return None,
    })
}

/// Why Node refuses arguments that fit the tool's listed schema. Its tool answers for an action, so
/// that is a result; the rest is an error of the request.
pub enum Refusal {
    Arguments(String),
    Action(String),
}

pub fn refusal(tool: &str, arguments: &Map<String, Value>) -> Option<Refusal> {
    if tool != "preview_act" {
        return mismatch(tool, arguments).map(Refusal::Arguments);
    }
    let action = arguments.get("action")?.as_str()?;
    let mut own = arguments.clone();
    if action == "scroll" {
        own.shift_remove("timeoutMs");
    }
    let wrong = invalid_argument(&action_schema(action)?, &own);
    wrong
        .or_else(|| mismatch(action, &own))
        .map(Refusal::Action)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn decoded(tool: Tool, arguments: &Value) -> Option<Request> {
        decode(tool, arguments.as_object().unwrap())
    }

    fn input(tool: Tool, arguments: &Value) -> Value {
        Value::Object(decoded(tool, arguments).unwrap().input)
    }

    #[test]
    fn an_action_keeps_its_own_fields() {
        let click = json!({
            "action": "click", "tabId": "tab_1", "locator": "role=button", "clickCount": 2,
            "timeoutMs": 900, "text": "ignored",
        });
        let request = decoded(Tool::Act, &click).unwrap();
        assert_eq!(request.operation, Operation::Click);
        assert_eq!(request.tab_id.as_deref(), Some("tab_1"));
        assert_eq!(request.timeout_ms, Some(900));
        assert_eq!(
            Value::Object(request.input),
            json!({ "locator": "role=button", "clickCount": 2, "timeoutMs": 900 })
        );
        for taken in [
            json!({ "action": "hover", "x": 0, "y": 4.5 }),
            json!({ "action": "type", "text": " " }),
            json!({ "action": "select", "selector": "select", "values": [] }),
            json!({ "action": "drag", "source": "a", "target": "b" }),
            json!({ "action": "upload", "paths": ["C:/a.png"] }),
            json!({ "action": "press", "key": "Enter", "modifiers": ["Control"] }),
            json!({ "action": "scroll", "deltaY": -10 }),
        ] {
            assert!(decoded(Tool::Act, &taken).is_some(), "{taken}");
        }
    }

    #[test]
    fn modifiers_are_refused_on_actions_other_than_press() {
        let click = json!({
            "action": "click", "locator": "a", "modifiers": ["Control"],
        });
        assert!(decoded(Tool::Act, &click).is_none());
        let said = match refusal("preview_act", click.as_object().unwrap()) {
            Some(Refusal::Action(said) | Refusal::Arguments(said)) => said,
            None => panic!("modifiers on click is taken"),
        };
        assert_eq!(said, "click does not take modifiers; only press does.");
        assert!(decoded(Tool::Act, &json!({ "action": "click", "locator": "a" })).is_some());
        assert!(
            decoded(
                Tool::Act,
                &json!({ "action": "press", "key": "a", "modifiers": ["Control"] })
            )
            .is_some()
        );
    }

    #[test]
    fn what_a_schema_refuses_is_nodes() {
        for (tool, refused) in [
            (Tool::Act, json!({})),
            (Tool::Act, json!({ "action": "fly" })),
            (Tool::Act, json!({ "action": "click" })),
            (Tool::Act, json!({ "action": "click", "x": 1 })),
            (
                Tool::Act,
                json!({ "action": "click", "x": 1, "y": 1, "locator": "a" }),
            ),
            (
                Tool::Act,
                json!({ "action": "click", "locator": "a", "clickCount": 4 }),
            ),
            (Tool::Act, json!({ "action": "press", "key": " Enter" })),
            (Tool::Act, json!({ "action": "scroll" })),
            (
                Tool::Act,
                json!({ "action": "select", "locator": "a", "values": vec!["v"; 101] }),
            ),
            (Tool::Dialog, json!({})),
            (Tool::Status, json!({ "tabId": " tab_1" })),
            (Tool::Status, json!({ "tabId": null })),
            (Tool::Status, json!({ "tabId": "t".repeat(129) })),
            (Tool::Status, json!({ "threadId": "thread-1" })),
            (
                Tool::Open,
                json!({ "tabId": "tab_1", "reuseExistingTab": false }),
            ),
            (
                Tool::Open,
                json!({ "target": { "kind": "url", "url": "https://a.test" } }),
            ),
            (Tool::Navigate, json!({})),
            (
                Tool::Navigate,
                json!({ "url": "a", "target": { "kind": "environment-port", "port": 1 } }),
            ),
            (
                Tool::Navigate,
                json!({ "target": { "kind": "environment-port", "port": 65_536 } }),
            ),
            (Tool::Navigate, json!({ "url": "a", "timeoutMs": 0 })),
            (Tool::Navigate, json!({ "url": "a", "timeoutMs": 1.5 })),
            (Tool::Resize, json!({ "mode": "fill", "width": 300 })),
            (Tool::Resize, json!({ "mode": "freeform", "width": 300 })),
            (
                Tool::Resize,
                json!({ "mode": "freeform", "width": 3840, "height": 2161 }),
            ),
            (
                Tool::Resize,
                json!({ "mode": "preset", "preset": "desktop-1920x1080" }),
            ),
            (Tool::SetAppearance, json!({ "colorScheme": "blue" })),
            (Tool::Evaluate, json!({ "expression": "" })),
            (Tool::WaitFor, json!({ "timeoutMs": 10 })),
            (Tool::WaitFor, json!({ "locator": "a", "selector": "b" })),
        ] {
            assert!(decoded(tool, &refused).is_none(), "{refused}");
        }
    }

    #[test]
    fn words_what_the_listed_schemas_cannot_say() {
        let area = "Custom viewport area must not exceed 8294400 pixels.";
        for (tool, arguments, words) in [
            (
                "preview_navigate",
                json!({}),
                "Provide exactly one of url or target.",
            ),
            (
                "preview_resize",
                json!({ "mode": "freeform", "width": 300 }),
                "Custom dimensions require both width and height.",
            ),
            (
                "preview_resize",
                json!({ "mode": "freeform", "width": 3840, "height": 2161 }),
                area,
            ),
            (
                "preview_wait_for",
                json!({}),
                "Provide at least one wait condition.",
            ),
            ("preview_act", json!({ "action": "click" }), ONE_TARGET),
            (
                "preview_act",
                json!({ "action": "scroll" }),
                "Provide deltaX or deltaY.",
            ),
            (
                "preview_act",
                json!({ "action": "drag", "source": "a" }),
                "Missing key\n  at [\"target\"]",
            ),
            (
                "preview_act",
                json!({ "action": "click", "locator": "a", "clickCount": 4 }),
                "Expected a value between 1 and 3\n  at [\"clickCount\"]",
            ),
            (
                "preview_act",
                json!({ "action": "press", "key": " Enter" }),
                "Expected a string with no leading or trailing whitespace\n  at [\"key\"]",
            ),
        ] {
            let said = match refusal(tool, arguments.as_object().unwrap()) {
                Some(Refusal::Arguments(said) | Refusal::Action(said)) => said,
                None => panic!("{arguments} is taken"),
            };
            assert_eq!(said, words, "{arguments}");
        }
        let fits = json!({ "action": "hover", "locator": "a" });
        assert!(refusal("preview_act", fits.as_object().unwrap()).is_none());
    }

    #[test]
    fn opening_prefers_the_target_and_keeps_silence_about_showing() {
        assert_eq!(
            input(Tool::Open, &json!({})),
            json!({ "reuseExistingTab": true })
        );
        assert_eq!(
            input(
                Tool::Open,
                &json!({ "url": "https://a.test", "show": false })
            ),
            json!({
                "url": "https://a.test", "open": false, "show": false, "reuseExistingTab": true,
            })
        );
        let target = json!({ "kind": "environment-port", "port": 5173, "path": "/a" });
        let both = json!({ "url": "http://localhost:5173", "target": target });
        let request = decoded(Tool::Open, &both).unwrap();
        assert_eq!(
            Value::Object(request.input),
            json!({ "reuseExistingTab": true })
        );
        assert_eq!(request.then_target, Some(target));
    }

    #[test]
    fn a_viewport_is_one_mode() {
        for taken in [
            json!({ "mode": "fill" }),
            json!({ "mode": "freeform", "width": 3840, "height": 2160 }),
            json!({ "mode": "preset", "preset": "iphone-se", "orientation": "landscape" }),
        ] {
            assert_eq!(input(Tool::Resize, &taken), taken);
        }
    }

    #[test]
    fn a_snapshot_asks_for_the_pixels_it_uses() {
        assert_eq!(
            input(Tool::Snapshot, &json!({})),
            json!({ "pixelsRequired": false })
        );
        assert_eq!(
            input(Tool::Snapshot, &json!({ "includeImage": true })),
            json!({})
        );
        assert_eq!(
            input(Tool::Snapshot, &json!({ "save": true })),
            json!({ "fullScreenshot": true })
        );
    }

    #[test]
    fn a_recording_is_stopped_with_its_transfer() {
        let request = decoded(Tool::RecordingStop, &json!({ "tabId": "tab_1" })).unwrap();
        assert_eq!(request.timeout_ms, Some(120_000));
        assert_eq!(
            Value::Object(request.input),
            json!({ "transferToEnvironment": true })
        );
    }
}
