//! What the connected settings screens share: the state of the server as a page shows it, and
//! inputs and selects that live between two renders.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::IconName;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::select::SelectEvent;
use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use serde_json::{Value, json};

use crate::data::DataError;
use crate::live::{self, Live};
use crate::ui::alert::{Alert, AlertVariant};
use crate::ui::button::{ButtonSize, ButtonVariant, IconButton};
use crate::ui::empty::{Empty, EmptyMediaVariant};
use crate::ui::input::input_state;
use crate::ui::input::{InputField, InputSize};
use crate::ui::select::{SelectList, SelectOption, SelectState, select_state};

/// The active server as a settings page sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerState {
    NoServer,
    Connecting,
    Offline(String),
    Refused(String),
    /// Connected, and the first configuration has not arrived.
    Loading,
    Ready,
}

impl ServerState {
    pub fn read(cx: &App) -> Self {
        let live = Live::get(cx);
        let configured = live.and_then(Live::server_config).is_some();
        match live.and_then(Live::connection) {
            None => Self::NoServer,
            Some(ConnectionStatus::Connected) if configured => Self::Ready,
            Some(ConnectionStatus::Connected) => Self::Loading,
            Some(ConnectionStatus::Connecting { .. }) => Self::Connecting,
            Some(ConnectionStatus::Disconnected) => Self::Offline(String::new()),
            Some(ConnectionStatus::Offline { reason, .. }) => Self::Offline(reason),
            Some(ConnectionStatus::AuthenticationNeeded { reason }) => Self::Refused(reason),
        }
    }

    /// The page shown instead of settings; `None` when they can be shown.
    pub fn notice(&self) -> Option<Empty> {
        let (title, description) = match self {
            Self::Ready => return None,
            Self::NoServer => (
                "Not connected to a server",
                "Connect to an Ortres server to see and change its settings.".to_owned(),
            ),
            Self::Connecting => ("Connecting", "Waiting for the server to answer.".to_owned()),
            Self::Loading => (
                "Loading settings",
                "Waiting for the server's configuration.".to_owned(),
            ),
            Self::Offline(reason) => ("Could not connect to the server", reason.clone()),
            Self::Refused(reason) => ("The server refused this app", reason.clone()),
        };
        Some(
            Empty::new("server-state")
                .icon(IconName::Globe, EmptyMediaVariant::Icon)
                .title(title)
                .description(description),
        )
    }
}

/// The configuration, only while its server is connected.
pub fn ready_config(cx: &App) -> Option<Arc<Value>> {
    (ServerState::read(cx) == ServerState::Ready)
        .then(|| Live::get(cx).and_then(Live::server_config))
        .flatten()
}

/// Whether this app holds `scope`. Unknown scopes leave the decision to the server.
pub fn holds_scope(scope: &str, cx: &App) -> bool {
    use crate::data::PermissionStatus;
    let status = Live::get(cx)
        .and_then(Live::data)
        .and_then(|data| data.status(None).ok());
    match status.map(|status| status.permission) {
        Some(PermissionStatus::Granted(scopes)) => scopes.iter().any(|held| held == scope),
        _ => true,
    }
}

/// `server.updateSettings` with one patch.
pub fn update_settings<V: 'static>(
    cx: &mut Context<V>,
    patch: Value,
    done: impl FnOnce(&mut V, Result<Value, DataError>, &mut Context<V>) + 'static,
) {
    live::call(cx, "server.updateSettings", json!({ "patch": patch }), done);
}

/// The result of an action, shown at the top of the page until it is closed.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub variant: AlertVariant,
    pub title: SharedString,
    pub detail: SharedString,
}

impl Notice {
    pub fn error(title: impl Into<SharedString>, detail: impl ToString) -> Self {
        Self {
            variant: AlertVariant::Error,
            title: title.into(),
            detail: detail.to_string().into(),
        }
    }

    pub fn success(title: impl Into<SharedString>, detail: impl Into<SharedString>) -> Self {
        Self {
            variant: AlertVariant::Success,
            title: title.into(),
            detail: detail.into(),
        }
    }

    pub fn alert(&self, on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Alert {
        let mut alert = Alert::new("settings-notice")
            .variant(self.variant)
            .title(self.title.clone())
            .action(
                IconButton::new("settings-notice-close", IconName::Close)
                    .label("Close")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconXs)
                    .on_click(on_close),
            );
        if !self.detail.is_empty() {
            alert = alert.description(self.detail.clone());
        }
        alert
    }
}

/// A text field at the width settings rows give their controls.
pub fn row_input(
    id: impl Into<SharedString>,
    state: Entity<InputState>,
    label: impl Into<SharedString>,
    disabled: bool,
) -> Div {
    div().w(px(240.)).child(
        InputField::new(id, state)
            .size(InputSize::Sm)
            .disabled(disabled)
            .aria_label(label),
    )
}

/// The button that puts one setting back to its default.
pub fn reset_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> IconButton {
    IconButton::new(id, IconName::Undo2)
        .label(label)
        .tooltip("Reset to default")
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::IconXs)
        .on_click(handler)
}

struct Input {
    state: Entity<InputState>,
    stored: SharedString,
    /// The value given to the screen last, so that leaving the field after Enter saves once.
    sent: Rc<RefCell<SharedString>>,
    _events: Subscription,
}

struct Area {
    state: Entity<TextareaState>,
    stored: SharedString,
    _events: Subscription,
}

struct Choice {
    state: Entity<SelectState>,
    options: Vec<SelectOption>,
    stored: SharedString,
    /// The value given to the screen last, so that picking it again changes nothing.
    sent: Rc<RefCell<SharedString>>,
    _events: Subscription,
}

/// How a text field looks when it is first drawn.
#[derive(Clone, Default)]
pub struct TextField {
    pub stored: SharedString,
    pub placeholder: SharedString,
    /// Shown as dots, and emptied once its value was handed over.
    pub secret: bool,
}

impl TextField {
    pub fn new(stored: impl Into<SharedString>, placeholder: impl Into<SharedString>) -> Self {
        Self {
            stored: stored.into(),
            placeholder: placeholder.into(),
            secret: false,
        }
    }

    pub fn secret(placeholder: impl Into<SharedString>) -> Self {
        Self {
            stored: SharedString::default(),
            placeholder: placeholder.into(),
            secret: true,
        }
    }
}

/// The inputs and selects of one screen, by key. The handler given at the first render stays, so
/// it must read the present state from the screen and capture only keys.
#[derive(Default)]
pub struct Form {
    inputs: HashMap<String, Input>,
    areas: HashMap<String, Area>,
    choices: HashMap<String, Choice>,
}

impl Form {
    /// A field that hands its value over on Enter or when it is left, and only when it changed.
    pub fn text<V: 'static>(
        &mut self,
        key: impl Into<String>,
        field: TextField,
        window: &mut Window,
        cx: &mut Context<V>,
        commit: impl Fn(&mut V, String, &mut Window, &mut Context<V>) + 'static,
    ) -> Entity<InputState> {
        let key = key.into();
        if let Some(input) = self.inputs.get_mut(&key) {
            if input.stored != field.stored {
                input.stored = field.stored.clone();
                if !input.state.focus_handle(cx).is_focused(window) {
                    *input.sent.borrow_mut() = field.stored.clone();
                    input
                        .state
                        .update(cx, |state, cx| state.set_value(field.stored, window, cx));
                }
            }
            return input.state.clone();
        }
        let state = new_input(&field, window, cx);
        let sent = Rc::new(RefCell::new(field.stored.clone()));
        let last = Rc::clone(&sent);
        let secret = field.secret;
        let events = cx.subscribe_in(&state, window, move |this, state, event, window, cx| {
            if !matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                return;
            }
            let value = state.read(cx).value();
            if *last.borrow() == value {
                return;
            }
            if secret {
                state.update(cx, |state, cx| state.set_value("", window, cx));
            } else {
                *last.borrow_mut() = value.clone();
            }
            commit(this, value.to_string(), window, cx);
        });
        self.inputs.insert(
            key,
            Input {
                state: state.clone(),
                stored: field.stored,
                sent,
                _events: events,
            },
        );
        state
    }

    /// A text area that hands its value over when it is left, and only when it changed.
    pub fn area<V: 'static>(
        &mut self,
        key: impl Into<String>,
        field: TextField,
        window: &mut Window,
        cx: &mut Context<V>,
        commit: impl Fn(&mut V, String, &mut Context<V>) + 'static,
    ) -> Entity<TextareaState> {
        let key = key.into();
        if let Some(area) = self.areas.get_mut(&key) {
            if area.stored != field.stored {
                area.stored = field.stored.clone();
                if !area.state.focus_handle(cx).is_focused(window) {
                    area.state
                        .update(cx, |state, cx| state.set_value(field.stored, window, cx));
                }
            }
            return area.state.clone();
        }
        let state = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).placeholder(field.placeholder);
            state.set_value(field.stored.clone(), window, cx);
            state
        });
        let mut last = field.stored.clone();
        let events = cx.subscribe(&state, move |this, state, event: &InputEvent, cx| {
            let value = state.read(cx).value();
            if matches!(event, InputEvent::Blur) && value != last {
                last = value.clone();
                commit(this, value.to_string(), cx);
            }
        });
        self.areas.insert(
            key,
            Area {
                state: state.clone(),
                stored: field.stored,
                _events: events,
            },
        );
        state
    }

    /// A field of a dialog: the screen draws again with each change and reads it with
    /// [`Form::value`]; Enter calls `submit`.
    pub fn draft<V: 'static>(
        &mut self,
        key: impl Into<String>,
        field: TextField,
        window: &mut Window,
        cx: &mut Context<V>,
        submit: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Entity<InputState> {
        let key = key.into();
        if let Some(input) = self.inputs.get(&key) {
            return input.state.clone();
        }
        let state = new_input(&field, window, cx);
        let events = cx.subscribe_in(
            &state,
            window,
            move |this, _, event, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => submit(this, window, cx),
                _ => {}
            },
        );
        self.inputs.insert(
            key,
            Input {
                state: state.clone(),
                stored: field.stored.clone(),
                sent: Rc::new(RefCell::new(field.stored)),
                _events: events,
            },
        );
        state
    }

    /// What a field holds now; empty before its first render.
    pub fn value(&self, key: &str, cx: &App) -> String {
        self.inputs
            .get(key)
            .map(|input| input.state.read(cx).value().to_string())
            .unwrap_or_default()
    }

    /// Whether a field was drawn since it was last forgotten.
    pub fn has(&self, key: &str) -> bool {
        self.inputs.contains_key(key)
    }

    /// A select that hands the chosen value over.
    pub fn select<V: 'static>(
        &mut self,
        key: impl Into<String>,
        options: Vec<SelectOption>,
        selected: &str,
        window: &mut Window,
        cx: &mut Context<V>,
        commit: impl Fn(&mut V, String, &mut Window, &mut Context<V>) + 'static,
    ) -> Entity<SelectState> {
        let key = key.into();
        let selected = SharedString::from(selected.to_owned());
        if let Some(choice) = self.choices.get_mut(&key) {
            let changed_options = choice.options != options;
            if changed_options || choice.stored != selected {
                choice.stored = selected.clone();
                *choice.sent.borrow_mut() = selected.clone();
                choice.options = options.clone();
                choice.state.update(cx, |state, cx| {
                    if changed_options {
                        state.set_items(SelectList::new(options), window, cx);
                    }
                    state.set_selected_value(&selected, window, cx);
                });
            }
            return choice.state.clone();
        }
        let index = options
            .iter()
            .position(|option| *option.value() == selected);
        let state = select_state(options.clone(), index, window, cx);
        let sent = Rc::new(RefCell::new(selected.clone()));
        let last = Rc::clone(&sent);
        let events = cx.subscribe_in(
            &state,
            window,
            move |this, _, event: &SelectEvent<SelectList>, window, cx| {
                let SelectEvent::Confirm(Some(value)) = event else {
                    return;
                };
                if last.replace(value.clone()) != *value {
                    commit(this, value.to_string(), window, cx);
                }
            },
        );
        self.choices.insert(
            key,
            Choice {
                state: state.clone(),
                options,
                stored: selected,
                sent,
                _events: events,
            },
        );
        state
    }

    /// Forgets the fields whose key starts with `prefix`; they are drawn again with what is
    /// stored. For a closed dialog, and after a change the server refused.
    pub fn forget(&mut self, prefix: &str) {
        self.inputs.retain(|key, _| !key.starts_with(prefix));
        self.areas.retain(|key, _| !key.starts_with(prefix));
        self.choices.retain(|key, _| !key.starts_with(prefix));
    }
}

fn new_input<V>(field: &TextField, window: &mut Window, cx: &mut Context<V>) -> Entity<InputState> {
    let state = input_state(window, cx, field.placeholder.clone());
    state.update(cx, |state, cx| {
        if field.secret {
            state.set_masked(true, window, cx);
        }
        if !field.stored.is_empty() {
            state.set_value(field.stored.clone(), window, cx);
        }
    });
    state
}

/// The text of a JSON field that is present and not blank.
pub fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

pub fn flag(value: &Value, key: &str) -> Option<bool> {
    value.get(key).and_then(Value::as_bool)
}

/// The entries of a JSON list; none when the field is missing.
pub fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}
