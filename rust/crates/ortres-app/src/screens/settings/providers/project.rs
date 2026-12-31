//! One project's own choice of which providers are on (`ProjectOverrideControl`): the sentence
//! that picks the project and what a row says about an override.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::server_settings::resolve_project_provider_instance_enabled;
use serde_json::{Map, Value, json};

use super::ProvidersScreen;
use super::rules::Row;
use super::strings as copy;
use crate::live::{self, Live};
use crate::screens::settings::connected::{Notice, flag, ready_config, reset_button, text};
use crate::ui::choice::Choice;

const ALL_PROJECTS: &str = "all";

/// The machine's projects as `(id, title)`.
pub fn projects(cx: &App) -> Vec<(String, String)> {
    let shell = Live::get(cx).and_then(Live::shell);
    let Some(snapshot) = shell.as_ref().and_then(|shell| shell.snapshot.as_ref()) else {
        return Vec::new();
    };
    snapshot
        .projects
        .iter()
        .filter_map(|row| {
            let row = row.value();
            let hidden = text(row, "archivedAt").is_some() || flag(row, "isScratch") == Some(true);
            let id = text(row, "id").filter(|_| !hidden)?;
            let title = text(row, "title").unwrap_or(id);
            Some((id.to_owned(), title.to_owned()))
        })
        .collect()
}

/// What the project itself says about the instance; `None` while it follows the machine.
pub fn override_of(settings: &Value, project: &str, instance: &str) -> Option<bool> {
    settings["projectSettingsOverrides"][project]["providerInstances"][instance]["enabled"]
        .as_bool()
}

/// `buildProviderInstanceOverridePatch` for one project: its entry afterwards, or `null`.
pub fn override_entry(
    settings: &Value,
    project: &str,
    instance: &str,
    value: Option<bool>,
) -> Value {
    let mut entry = settings["projectSettingsOverrides"][project]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut instances = entry
        .remove("providerInstances")
        .and_then(|it| it.as_object().cloned())
        .unwrap_or_default();
    let mut own = instances
        .get(instance)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    match value {
        Some(enabled) => own.insert("enabled".to_owned(), json!(enabled)),
        None => own.remove("enabled"),
    };
    if own.is_empty() {
        instances.remove(instance);
    } else {
        instances.insert(instance.to_owned(), Value::Object(own));
    }
    if entry.is_empty() && instances.is_empty() {
        return Value::Null;
    }
    entry.insert("providerInstances".to_owned(), Value::Object(instances));
    Value::Object(entry)
}

impl ProvidersScreen {
    fn supports_projects(&self) -> bool {
        // Older servers silently ignore provider overrides.
        self.config()
            .pointer("/environment/capabilities/projectProviderInstanceOverrides")
            == Some(&Value::Bool(true))
    }

    /// The project the switches apply to; `None` for all of them.
    pub(super) fn active_project(&self) -> Option<&str> {
        let wanted = self.project.as_deref()?;
        (self.supports_projects() && self.projects.iter().any(|(id, _)| id == wanted))
            .then_some(wanted)
    }

    pub(super) fn enabled_in_scope(&self, row: &Row) -> bool {
        let Some(project) = self.active_project() else {
            return row.enabled();
        };
        let none = Map::new();
        let settings = self.settings().as_object().unwrap_or(&none);
        resolve_project_provider_instance_enabled(settings, Some(project), &row.id)
    }

    pub(super) fn write_override(
        &mut self,
        instance: &str,
        value: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some(project) = self.active_project().map(str::to_owned) else {
            return;
        };
        if !self.can_write {
            return;
        }
        let entry = override_entry(self.settings(), &project, instance, value);
        let request = json!({
            "patch": { "projectSettingsOverrides": { project.as_str(): entry.clone() } },
        });
        if let Some(config) = &mut self.config
            && let Some(settings) = std::sync::Arc::make_mut(config)
                .get_mut("settings")
                .and_then(Value::as_object_mut)
        {
            let all = settings
                .entry("projectSettingsOverrides")
                .or_insert_with(|| json!({}));
            if let Some(all) = all.as_object_mut() {
                if entry.is_null() {
                    all.remove(&project);
                } else {
                    all.insert(project, entry);
                }
            }
        }
        live::call(cx, "server.updateSettings", request, |this, result, cx| {
            if let Err(error) = result {
                this.config = ready_config(cx);
                this.notice = Some(Notice::error(copy::UPDATE_FAILED, error));
                cx.notify();
            }
        });
        cx.notify();
    }

    /// "Applying settings for <project> on <machine>".
    pub(super) fn scope_sentence(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.supports_projects() || self.projects.is_empty() {
            return None;
        }
        let picked = cx.listener(|this, value: &SharedString, _, cx| {
            this.project = (value.as_ref() != ALL_PROJECTS).then(|| value.to_string());
            cx.notify();
        });
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .text_sm()
                .text_color(self.theme.colors.muted_foreground)
                .child(copy::APPLYING_SETTINGS_FOR)
                .child(
                    Choice::new(
                        "providers-project",
                        self.active_project().unwrap_or(ALL_PROJECTS).to_owned(),
                    )
                    .width(200.)
                    .aria_label(copy::APPLYING_SETTINGS_FOR)
                    .option(ALL_PROJECTS, copy::ALL_PROJECTS)
                    .options(self.projects.clone())
                    .on_pick(picked),
                )
                .child(copy::ON)
                .child(self.environment_label()),
        )
    }

    /// Where an overridden switch comes from, and the way back to the machine's setting.
    pub(super) fn override_marks(&self, row: &Row, cx: &mut Context<Self>) -> Option<Div> {
        let project = self.active_project()?;
        let value = override_of(self.settings(), project, &row.id)?;
        let device = row.enabled();
        let foreground = self.theme.colors.foreground;
        let muted = self.theme.colors.muted_foreground;
        let primary = self.theme.colors.primary;
        let layers = Popover::new(SharedString::from(format!("override-{}", row.id)))
            .trigger(
                KitButton::new(SharedString::from(format!("override-from-{}", row.id)))
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::Layers).size_3().text_color(primary))
                    .tooltip(copy::OVERRIDDEN)
                    .accessibility_label(copy::OVERRIDDEN_WHERE),
            )
            .content(move |_, _, _| {
                let line = |label: &'static str, on: bool, effective: bool| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .rounded_md()
                        .px_2()
                        .py_1()
                        .text_sm()
                        .text_color(if effective { foreground } else { muted })
                        .when(effective, |it| it.bg(foreground.opacity(0.06)))
                        .child(label)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(if on { copy::STATE_ON } else { copy::STATE_OFF })
                                .child(div().size_3p5().when(effective, |it| {
                                    it.child(
                                        Icon::new(IconName::Check).size_3p5().text_color(primary),
                                    )
                                })),
                        )
                };
                div()
                    .w(px(224.))
                    .child(line(copy::LAYER_PROJECT, value, true))
                    .child(line(copy::LAYER_DEVICE, device, false))
            });
        let id = row.id.clone();
        let reset = reset_button(
            SharedString::from(format!("override-reset-{}", row.id)),
            format!("Reset {} enablement to default", row.name()),
            cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.write_override(&id, None, cx);
            }),
        )
        .tooltip(copy::RESET_TO_DEVICE)
        .disabled(!self.can_write);
        Some(div().flex().items_center().child(layers).child(reset))
    }
}
