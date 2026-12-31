//! Adding, editing and testing an SSH device host: `DeviceHostEditor.tsx`,
//! `deviceHostConnectionChecks.ts` and the SSH half of `DeviceSourcesSettings.tsx`.

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::data::{DataError, SETTINGS_WRITE};
use crate::live;
use crate::live::commands::{new_id, reason};
use crate::screens::settings::connected::{Notice, holds_scope, ready_config, update_settings};
use crate::ui::dialog::Dialog;
use crate::ui::input::{InputField, InputSize, input_state};
use crate::ui::{Button, ButtonSize, ButtonVariant};

use super::view::DevicesScreen;
use super::{SshHost, copy};

pub(super) struct HostEditor {
    id: String,
    /// The saved host being changed, as the server sent it; `None` for a new one.
    original: Option<Value>,
    label: Entity<InputState>,
    target: Entity<InputState>,
    identity_file: Entity<InputState>,
    port: Entity<InputState>,
    /// The last test and the destination it was made for.
    check: Option<(String, Check)>,
    saving: bool,
    error: Option<String>,
    _events: Vec<Subscription>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Check {
    Pending,
    Local,
    /// The platforms the host can run.
    Connected(Vec<&'static str>),
    Failed(String),
}

/// `parseDeviceHostDraft`: the host these fields describe, or `None` while they are not one.
/// A missing name is taken from the target, which is enough to test the connection.
pub(super) fn draft_host(
    id: &str,
    label: &str,
    target: &str,
    identity_file: &str,
    port: &str,
) -> Option<Value> {
    let target = target.trim();
    if target.is_empty() || target.starts_with('-') || target.contains(char::is_whitespace) {
        return None;
    }
    let label = Some(label.trim()).filter(|label| !label.is_empty());
    let mut host =
        json!({ "kind": "ssh", "id": id, "label": label.unwrap_or(target), "target": target });
    let identity_file = identity_file.trim();
    if !identity_file.is_empty() {
        host["identityFile"] = json!(identity_file);
    }
    let port = port.trim();
    if !port.is_empty() {
        host["port"] = json!(port.parse::<u16>().ok().filter(|port| *port > 0)?);
    }
    Some(host)
}

fn destination(host: &Value) -> [&Value; 3] {
    [&host["target"], &host["port"], &host["identityFile"]]
}

/// `updateDeviceHosts` for a save, over the entries as the server sent them.
pub(super) fn with_host(
    hosts: &[Value],
    mut host: Value,
    original: Option<&Value>,
) -> Result<Vec<Value>, &'static str> {
    let by_destination = |wanted: &Value| {
        let mut matches = hosts
            .iter()
            .filter(|candidate| destination(candidate) == destination(wanted));
        match (matches.next(), matches.next()) {
            (Some(_), Some(_)) => Err(copy::SEVERAL_HOSTS_MATCH),
            (first, _) => Ok(first),
        }
    };
    let original = original.unwrap_or(&host);
    let existing = match hosts.iter().find(|entry| entry["id"] == original["id"]) {
        Some(found) => Some(found),
        None => match by_destination(original)? {
            Some(found) => Some(found),
            None => by_destination(&host)?,
        },
    };
    let mut next = hosts.to_vec();
    match existing.map(|found| found["id"].clone()) {
        Some(id) => {
            host["id"] = id.clone();
            for entry in next.iter_mut().filter(|entry| entry["id"] == id) {
                *entry = host.clone();
            }
        }
        None => next.push(host),
    }
    Ok(next)
}

/// The saved entry of `host`, with only the fields that were set.
fn saved_value(host: &SshHost, cx: &App) -> Value {
    let config = ready_config(cx);
    let stored = config
        .as_ref()
        .and_then(|config| config["settings"]["deviceHosts"].as_array())
        .and_then(|hosts| hosts.iter().find(|entry| entry["id"] == host.id.as_str()));
    match stored {
        Some(stored) => stored.clone(),
        None => {
            let mut value = json!({ "kind": "ssh", "id": host.id, "label": host.label,
                "target": host.target, "port": host.port });
            if !host.identity_file.is_empty() {
                value["identityFile"] = json!(host.identity_file);
            }
            value
        }
    }
}

/// The answer of `device.testHost`.
fn check_of(answer: Result<Value, DataError>) -> Check {
    match answer {
        Err(error) => Check::Failed(reason(&error)),
        Ok(summary) if summary["kind"] == "local" => Check::Local,
        Ok(summary) => Check::Connected(
            summary["platforms"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|platform| platform["status"] == "available")
                .map(|platform| match platform["platform"].as_str() {
                    Some("ios") => copy::IOS,
                    _ => copy::ANDROID,
                })
                .collect(),
        ),
    }
}

fn summary_words(check: Option<&Check>) -> &'static str {
    match check {
        None => copy::CHECK_BEFORE_SAVING,
        Some(Check::Pending) => copy::CHECKING_ENVIRONMENTS,
        Some(Check::Failed(_)) => copy::ONE_CHECK_FAILED,
        Some(_) => copy::CHECKS_PASSED,
    }
}

fn check_words(check: &Check) -> String {
    match check {
        Check::Pending => copy::CHECKING.to_owned(),
        Check::Local => copy::ALREADY_LOCAL.to_owned(),
        Check::Connected(platforms) if platforms.is_empty() => copy::CONNECTED.to_owned(),
        Check::Connected(platforms) => format!("{} · {}", copy::CONNECTED, platforms.join(", ")),
        Check::Failed(error) => format!("{} · {error}", copy::FAILED),
    }
}

impl HostEditor {
    fn value(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    /// The host the fields describe now.
    fn draft(&self, cx: &App) -> Option<Value> {
        draft_host(
            &self.id,
            &Self::value(&self.label, cx),
            &Self::value(&self.target, cx),
            &Self::value(&self.identity_file, cx),
            &Self::value(&self.port, cx),
        )
    }

    /// What a test result was made for: a changed destination has not been tested.
    fn key(&self, cx: &App) -> String {
        json!([
            Self::value(&self.target, cx).trim(),
            Self::value(&self.port, cx).trim(),
            Self::value(&self.identity_file, cx).trim()
        ])
        .to_string()
    }

    fn check(&self, cx: &App) -> Option<&Check> {
        let key = self.key(cx);
        self.check
            .as_ref()
            .filter(|(tested, _)| *tested == key)
            .map(|(_, check)| check)
    }

    fn can_save(&self, cx: &App) -> bool {
        !self.saving
            && self.check(cx) != Some(&Check::Pending)
            && !Self::value(&self.label, cx).trim().is_empty()
            && self.draft(cx).is_some()
    }
}

impl DevicesScreen {
    /// Puts `words` at the end of one field of the open editor, as typing does.
    #[cfg(test)]
    pub(super) fn type_in_editor(
        &self,
        field: &str,
        words: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &self.editor else {
            return;
        };
        let input = match field {
            "name" => &editor.label,
            "target" => &editor.target,
            _ => &editor.port,
        };
        input.update(cx, |input, cx| {
            let value = format!("{}{words}", input.value());
            input.set_value(value, window, cx);
        });
        cx.notify();
    }

    /// Opens the editor for a new host, or for the saved `host`.
    pub(super) fn open_host_editor(
        &mut self,
        host: Option<&SshHost>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let original = host.map(|host| saved_value(host, cx));
        let text = |key: &str| match original.as_ref().map(|host| &host[key]) {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Number(number)) => number.to_string(),
            _ => String::new(),
        };
        let mut events = Vec::new();
        let mut field = |value: String, placeholder: &'static str| {
            let state = input_state(window, cx, placeholder);
            state.update(cx, |state, cx| state.set_value(value, window, cx));
            events.push(
                cx.subscribe(&state, |this: &mut Self, _, event, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => this.save_host(cx),
                    _ => {}
                }),
            );
            state
        };
        let label = field(text("label"), copy::EXAMPLE_HOST_NAME);
        let target = field(text("target"), copy::TARGET_PLACEHOLDER);
        let identity_file = field(text("identityFile"), copy::IDENTITY_PLACEHOLDER);
        let port = field(text("port"), copy::PORT_PLACEHOLDER);
        label.update(cx, |state, cx| state.focus(window, cx));
        let id = host.map_or_else(new_id, |host| host.id.clone());
        self.editor = Some(HostEditor {
            id,
            original,
            label,
            target,
            identity_file,
            port,
            check: None,
            saving: false,
            error: None,
            _events: events,
        });
        cx.notify();
    }

    fn close_host_editor(&mut self, cx: &mut Context<Self>) {
        if self.editor.as_ref().is_some_and(|editor| !editor.saving) {
            self.editor = None;
            cx.notify();
        }
    }

    fn save_host(&mut self, cx: &mut Context<Self>) {
        let can_write = self.model().can_mutate();
        let connected = self.is_connected();
        let hosts = ready_config(cx)
            .and_then(|config| config["settings"]["deviceHosts"].as_array().cloned())
            .unwrap_or_default();
        let Some(editor) = &mut self.editor else {
            return;
        };
        if !can_write || !editor.can_save(cx) {
            return;
        }
        let Some(host) = editor.draft(cx) else {
            return;
        };
        if !connected {
            self.editor = None;
            self.dispatch(json!({ "type": "updateSshHost", "host": host }), cx);
            return;
        }
        match with_host(&hosts, host, editor.original.as_ref()) {
            Err(problem) => editor.error = Some(format!("{}. {problem}", copy::HOST_NOT_SAVED)),
            Ok(hosts) => {
                editor.saving = true;
                editor.error = None;
                update_settings(
                    cx,
                    json!({ "deviceHosts": hosts }),
                    |this: &mut Self, answer, cx| {
                        match answer {
                            Ok(_) => this.editor = None,
                            Err(error) => {
                                if let Some(editor) = &mut this.editor {
                                    editor.saving = false;
                                    editor.error = Some(format!(
                                        "{}. {}",
                                        copy::HOST_NOT_SAVED_EVERYWHERE,
                                        reason(&error)
                                    ));
                                }
                            }
                        }
                        cx.notify();
                    },
                );
            }
        }
        cx.notify();
    }

    fn test_draft(&mut self, cx: &mut Context<Self>) {
        let allowed = holds_scope(SETTINGS_WRITE, cx);
        let Some(editor) = &mut self.editor else {
            return;
        };
        let Some(host) = editor.draft(cx) else {
            return;
        };
        let key = editor.key(cx);
        if !allowed {
            editor.check = Some((key, Check::Failed(copy::CANNOT_TEST.to_owned())));
            cx.notify();
            return;
        }
        editor.check = Some((key.clone(), Check::Pending));
        let id = editor.id.clone();
        live::call(
            cx,
            "device.testHost",
            host,
            move |this: &mut Self, answer, cx| {
                if let Some(editor) = this.editor.as_mut().filter(|editor| editor.id == id) {
                    editor.check = Some((key, check_of(answer)));
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    /// "Test connection" of a saved host; the result is told at the top of the page.
    pub(super) fn test_saved_host(&mut self, host: &SshHost, cx: &mut Context<Self>) {
        if self.testing.is_some() {
            return;
        }
        let label = host.label.clone();
        let environment = self.environment_label();
        if !holds_scope(SETTINGS_WRITE, cx) {
            let check = Check::Failed(copy::CANNOT_TEST.to_owned());
            self.tell_check(&label, &environment, &check, cx);
            return;
        }
        let value = saved_value(host, cx);
        self.testing = Some(host.id.clone());
        live::call(
            cx,
            "device.testHost",
            value,
            move |this: &mut Self, answer, cx| {
                this.testing = None;
                this.tell_check(&label, &environment, &check_of(answer), cx);
            },
        );
        cx.notify();
    }

    fn environment_label(&self) -> String {
        self.model()
            .environments
            .first()
            .map(|environment| environment.label.clone())
            .unwrap_or_default()
    }

    fn tell_check(
        &mut self,
        label: &str,
        environment: &str,
        check: &Check,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some(match check {
            Check::Failed(error) => Notice::error(
                format!("{label}: {}", copy::ONE_ENVIRONMENT_FAILED),
                format!("{environment}: {error}"),
            ),
            _ => Notice::success(
                format!("{label}: {}", copy::HOST_PASSED),
                copy::HOST_PASSED_DETAIL,
            ),
        });
        cx.notify();
    }

    pub(super) fn host_dialog(&self, cx: &mut Context<Self>) -> Option<Dialog> {
        let editor = self.editor.as_ref()?;
        let colors = &self.theme().colors;
        let (muted, destructive) = (colors.muted_foreground, colors.destructive);
        let saving = editor.saving;
        let field = |id: &'static str, label: &'static str, state: &Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(div().text_sm().child(label))
                .child(
                    InputField::new(id, state.clone())
                        .size(InputSize::Sm)
                        .disabled(saving)
                        .aria_label(label),
                )
        };
        let check = editor.check(cx).cloned();
        let test = Button::new("device-host-test")
            .label(copy::TEST_CONNECTION)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(saving || check == Some(Check::Pending) || editor.draft(cx).is_none())
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.test_draft(cx)));
        let environment = self.environment_label();
        let failed = matches!(check, Some(Check::Failed(_)));
        let body = div()
            .px_6()
            .pb_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(field("device-host-name", copy::NAME, &editor.label))
            .child(field(
                "device-host-target",
                copy::SSH_TARGET,
                &editor.target,
            ))
            .child(div().text_sm().text_color(muted).child(copy::SSH_OPTIONS))
            .child(field(
                "device-host-identity",
                copy::IDENTITY_FILE,
                &editor.identity_file,
            ))
            .child(field("device-host-port", copy::PORT, &editor.port))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(copy::RESOLVED_SEPARATELY),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(summary_words(check.as_ref())),
                    )
                    .child(test),
            )
            .when_some(check, |body, check| {
                body.child(
                    div()
                        .text_xs()
                        .text_color(if failed { destructive } else { muted })
                        .child(format!("{environment}: {}", check_words(&check))),
                )
            })
            .when_some(editor.error.clone(), |body, error| {
                body.child(div().text_xs().text_color(destructive).child(error))
            });
        let cancel = Button::new("device-host-cancel")
            .label(copy::CANCEL)
            .variant(ButtonVariant::Ghost)
            .disabled(saving)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_host_editor(cx)));
        let save = Button::new("device-host-save")
            .label(copy::SAVE_HOST)
            .disabled(!editor.can_save(cx))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save_host(cx)));
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.close_host_editor(cx);
            }
        });
        let title = match editor.original {
            None => copy::ADD_DEVICE_HOST,
            Some(_) => copy::EDIT_DEVICE_HOST,
        };
        Some(
            Dialog::new("device-host-dialog")
                .open(true)
                .dismissible(!saving)
                .show_close_button(!saving)
                .title(title)
                .description(format!(
                    "{} {}",
                    copy::CONNECT_FROM.replace("{environment}", &environment),
                    copy::SAME_MACHINE_SKIPPED
                ))
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .child(body)
                .footer(div().flex().justify_end().gap_2().child(cancel).child(save)),
        )
    }
}
