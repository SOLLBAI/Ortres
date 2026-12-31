//! The open instance: `ProviderInstanceCard.tsx` in its editor mode.

use gpui_kit::component::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;

use super::drivers::{ConfigField, Control, EnvironmentField, config_fields};
use super::rules::{self, Row, UpdateState};
use super::strings as copy;
use super::{ProvidersScreen, Question};
use crate::live;
use crate::screens::settings::connected::{Notice, TextField, flag, reset_button, row_input, text};
use crate::ui::badge::{Badge, BadgeSize, BadgeVariant};
use crate::ui::button::{Button, ButtonSize, ButtonVariant, IconButton};
use crate::ui::select::{Select, SelectOption, SelectSize};
use crate::ui::settings::{SettingsRow, SettingsSection};
use crate::ui::switch::Switch;

/// What a config select without a stored value stands for.
fn default_choice(key: &str) -> &'static str {
    match key {
        "toolProfile" => "auto",
        "idleCompaction" => "default",
        "authMethod" => "oauth-personal",
        "source" => "registry",
        _ => "",
    }
}

impl ProvidersScreen {
    pub(super) fn editor(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(self.editor_heading(row, cx))
            .child(self.identity_section(row, window, cx))
            .children(self.setup_section(row, window, cx))
            .children(self.runtime_section(row, window, cx))
            .child(self.variables_section(row, window, cx))
            .children(row.definition().is_some().then(|| {
                SettingsSection::new("instance-models", copy::MODELS)
                    .child(self.models_section(row, window, cx))
            }))
            .into_any_element()
    }

    fn editor_heading(&self, row: &Row, cx: &mut Context<Self>) -> Div {
        let badge = row.definition().and_then(|driver| driver.badge);
        let version = rules::live_provider(self.config(), &row.id)
            .and_then(|live| text(live, "version"))
            .map(rules::version_label);
        let id = row.id.clone();
        let action = if !self.can_manage {
            None
        } else if !row.is_default {
            Some(
                IconButton::new("instance-delete", IconName::Delete)
                    .label(format!("Delete instance {id}"))
                    .tooltip(copy::REMOVE)
                    .variant(ButtonVariant::GhostDestructive)
                    .size(ButtonSize::IconXs)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.question = Some(Question::Delete(id.clone()));
                        cx.notify();
                    })),
            )
        } else {
            row.stored.then(|| {
                reset_button(
                    "instance-reset",
                    format!("Reset {} provider settings to default", row.name()),
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.question = Some(Question::Reset(id.clone()));
                        cx.notify();
                    }),
                )
            })
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.mark(row))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(row.name()),
            )
            .children(badge.map(|badge| {
                Badge::new("instance-badge", badge)
                    .variant(BadgeVariant::Warning)
                    .size(BadgeSize::Sm)
            }))
            .children(version.map(|version| {
                div()
                    .text_size(self.theme.typography.text_2xs)
                    .text_color(self.theme.colors.muted_foreground)
                    .child(version)
            }))
            .children(action)
    }

    fn status_block(&self, row: &Row, cx: &mut Context<Self>) -> Div {
        let colors = &self.theme.colors;
        let small = self.theme.typography.text_2xs;
        let enabled = row.enabled();
        let live = rules::live_provider(self.config(), &row.id);
        let status = rules::status(live, enabled);
        let line = match &status.detail {
            Some(detail) => format!("{} · {detail}", status.headline),
            None => status.headline.clone(),
        };
        let mut block = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_3()
            .text_sm()
            .child(copy::STATUS)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_color(colors.muted_foreground)
                    .children(
                        self.status_color(status.key)
                            .map(|color| div().flex_none().size_1p5().rounded_full().bg(color)),
                    )
                    .child(div().min_w_0().child(line)),
            );
        let Some(live) = live else {
            return block;
        };
        let state = rules::update_state(live);
        if let Some(advice) = rules::advice(live, enabled) {
            let updating = self.is_updating(&row.id, Some(live));
            block = block.child(div().child(advice.title)).child(
                div()
                    .text_color(if advice.strong {
                        colors.warning_foreground
                    } else {
                        colors.muted_foreground
                    })
                    .child(advice.detail.clone()),
            );
            let progress = match &state {
                _ if !updating => None,
                Some(UpdateState::Running(Some(message))) => Some(message.clone()),
                _ => Some(copy::STARTING_UPDATE.to_owned()),
            };
            if advice.can_run && self.can_manage {
                let label = match &advice.target {
                    _ if updating => copy::UPDATING.to_owned(),
                    Some(target) => format!("Install {}", rules::version_label(target)),
                    None => copy::UPDATE_NOW.to_owned(),
                };
                let (row, target) = (row.clone(), advice.target.clone());
                block = block.child(
                    div().flex().child(
                        Button::new("instance-update")
                            .label(label)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .disabled(updating)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.run_update(&row, target.clone(), cx);
                            })),
                    ),
                );
            }
            block = block.children(progress.map(|progress| {
                div()
                    .text_size(small)
                    .text_color(colors.muted_foreground)
                    .child(progress)
            }));
            if let Some(command) = advice.command {
                let copied = command.clone();
                let name = row.name();
                block = block
                    .when(advice.can_run && self.can_manage, |block| {
                        block.child(
                            div()
                                .text_size(small)
                                .text_color(colors.muted_foreground)
                                .child(copy::UPDATE_MANUALLY),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .px_2()
                                    .py_1()
                                    .rounded(self.theme.sizes.radius_md)
                                    .bg(colors.code_background)
                                    .text_color(colors.code_foreground)
                                    .text_size(self.theme.typography.code_size)
                                    .child(command),
                            )
                            .child(
                                IconButton::new("instance-copy-command", IconName::Copy)
                                    .label("Copy update command")
                                    .tooltip(copy::COPY_COMMAND)
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::IconXs)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            copied.clone(),
                                        ));
                                        this.notice = Some(Notice::success(
                                            format!("{name} update command copied"),
                                            "Run it in a terminal when you are ready to update.",
                                        ));
                                        cx.notify();
                                    })),
                            ),
                    );
            }
        }
        if let Some(UpdateState::Problem(message) | UpdateState::Restart(message)) = state {
            block = block.child(div().text_color(colors.warning_foreground).child(message));
        }
        if let Some(action) = live.get("auth").and_then(|auth| auth.get("action"))
            && let (Some(url), Some(elicitation)) =
                (text(action, "url"), text(action, "elicitationId"))
        {
            let (id, url, elicitation) = (row.id.clone(), url.to_owned(), elicitation.to_owned());
            block = block
                .children(text(action, "message").map(|message| div().child(message.to_owned())))
                .child(
                    div()
                        .text_size(small)
                        .text_color(colors.muted_foreground)
                        .child(url.clone()),
                )
                .child(
                    div().flex().child(
                        Button::new("instance-continue-auth")
                            .icon(IconName::ExternalLink)
                            .label(copy::CONTINUE_AUTHENTICATION)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .disabled(!self.can_manage)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.accept_url(&id, &url, &elicitation, cx);
                            })),
                    ),
                );
        }
        block
    }

    fn accept_url(&mut self, id: &str, url: &str, elicitation: &str, cx: &mut Context<Self>) {
        if !super::auth::is_web_url(url) {
            self.notice = Some(Notice::error(
                copy::CONTINUE_FAILED,
                copy::NOT_A_WEB_ADDRESS,
            ));
            return cx.notify();
        }
        cx.open_url(url);
        live::call(
            cx,
            "server.acceptAcpRegistryUrlAuth",
            json!({ "instanceId": id, "elicitationId": elicitation }),
            |this, result, cx| {
                match result {
                    Ok(answer) if flag(&answer, "accepted") == Some(false) => {
                        this.notice = Some(Notice::error(
                            copy::REQUEST_EXPIRED,
                            copy::REQUEST_EXPIRED_DETAIL,
                        ));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        this.notice = Some(Notice::error(copy::CONTINUE_FAILED, error));
                    }
                }
                cx.notify();
            },
        );
    }

    fn identity_section(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let disabled = !self.can_manage;
        let label = row
            .definition()
            .map_or(copy::INSTANCE_LABEL, |driver| driver.label);
        let stored = text(&row.instance, "displayName").unwrap_or_default();
        let id = row.id.clone();
        let name = self.form.text(
            format!("instance-{id}-name"),
            TextField::new(stored.to_owned(), label),
            window,
            cx,
            move |this, value, _, cx| {
                let value = value.trim();
                let value = (!value.is_empty()).then(|| json!(value));
                this.edit(
                    &id,
                    |row| rules::with_field(&row.instance, "displayName", value),
                    cx,
                );
            },
        );
        let id = row.id.clone();
        let color = text(&row.instance, "accentColor").unwrap_or_default();
        let color = self.form.text(
            format!("instance-{id}-color"),
            TextField::new(color.to_owned(), ""),
            window,
            cx,
            move |this, value, _, cx| {
                let color = rules::accent_color(&value).map(|color| json!(color));
                if color.is_none() && !value.trim().is_empty() {
                    this.form.forget(&format!("instance-{id}-color"));
                    this.notice = Some(Notice::error(copy::ACCENT_COLOR, copy::USE_A_HEX_COLOR));
                    return cx.notify();
                }
                this.edit(
                    &id,
                    |row| rules::with_field(&row.instance, "accentColor", color),
                    cx,
                );
            },
        );
        let section = SettingsSection::new("instance-identity", copy::STATUS)
            .hide_title(true)
            .child(self.status_block(row, cx))
            .child(
                SettingsRow::new("instance-name", copy::DISPLAY_NAME).control(row_input(
                    "instance-name-input",
                    name,
                    copy::DISPLAY_NAME,
                    disabled,
                )),
            )
            .child(
                SettingsRow::new("instance-color", copy::ACCENT_COLOR)
                    .description(copy::ACCENT_COLOR_DESCRIPTION)
                    .control(
                        row_input("instance-color-input", color, copy::HEX_COLOR, disabled)
                            .w(px(110.)),
                    ),
            );
        self.inference_rows(section, row, window, cx)
    }

    fn inference_rows(
        &mut self,
        mut section: SettingsSection,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let disabled = !self.can_manage;
        let servers = rules::inference_servers(self.config());
        let linked = text(&row.instance, "inferenceServerId").unwrap_or_default();
        let server = servers.iter().find(|(id, _, _)| id == linked);
        if !servers.is_empty() || !linked.is_empty() {
            let mut options = vec![SelectOption::new("", copy::NONE)];
            options.extend(servers.iter().map(|(id, name, enabled)| {
                let suffix = if *enabled { "" } else { " (disabled)" };
                SelectOption::new(id.clone(), format!("{name}{suffix}"))
            }));
            if server.is_none() && !linked.is_empty() {
                options.push(SelectOption::new(
                    linked.to_owned(),
                    format!("{linked} (removed)"),
                ));
            }
            let id = row.id.clone();
            let state = self.form.select(
                format!("instance-{id}-inference"),
                options,
                linked,
                window,
                cx,
                move |this, value, _, cx| {
                    let value = (!value.is_empty()).then(|| json!(value));
                    this.edit(
                        &id,
                        |row| rules::with_field(&row.instance, "inferenceServerId", value),
                        cx,
                    );
                },
            );
            section = section.child(
                SettingsRow::new("instance-inference", copy::INFERENCE_SERVER)
                    .description(copy::INFERENCE_SERVER_DESCRIPTION)
                    .control(
                        div().w(px(240.)).child(
                            Select::new("instance-inference-select", state)
                                .size(SelectSize::Sm)
                                .disabled(disabled)
                                .aria_label(copy::INFERENCE_SERVER),
                        ),
                    ),
            );
        }
        let runs_on_linked = server.is_some_and(|(_, _, enabled)| *enabled);
        if !linked.is_empty() && !runs_on_linked {
            let reason = match server {
                Some((_, name, _)) => format!(
                    "{name} is disabled in Settings, Inference. Enable it or pick another server."
                ),
                None => format!(
                    "The linked server {linked} is no longer registered. Pick another server or None."
                ),
            };
            section = section.child(
                SettingsRow::new(
                    "instance-inference-warning",
                    copy::INFERENCE_SERVER_UNAVAILABLE,
                )
                .description(reason),
            );
        }
        let id = row.id.clone();
        section.child(
            SettingsRow::new("instance-local", copy::RUNS_LOCAL_MODELS)
                .description(match server {
                    Some((_, name, true)) => format!("Linked to {name}"),
                    _ => copy::RUNS_LOCAL_MODELS_DESCRIPTION.to_owned(),
                })
                .control(
                    Switch::new("instance-local-switch")
                        .checked(
                            runs_on_linked || text(&row.instance, "inference") == Some("local"),
                        )
                        .disabled(disabled || runs_on_linked)
                        .aria_label(copy::RUNS_LOCAL_MODELS)
                        .on_change(cx.listener(move |this, on: &bool, _, cx| {
                            let value = on.then(|| json!("local"));
                            this.edit(
                                &id,
                                |row| rules::with_field(&row.instance, "inference", value),
                                cx,
                            );
                        })),
                ),
        )
    }

    fn setup_section(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SettingsSection> {
        // Ortres's own Codex has its sign-in; every other provider uses the account row.
        let managed = super::setup::is_managed_codex(row);
        let account = (!managed).then(|| self.auth_row(row, window, cx)).flatten();
        let installs = if managed {
            self.codex_rows(row, window, cx)
        } else if row.driver == "antigravity" {
            self.antigravity_rows(row, cx)
        } else {
            Vec::new()
        };
        let live = rules::live_provider(self.config(), &row.id);
        let uses_key = row.driver == "cursor"
            && live
                .and_then(|live| live.get("setup"))
                .and_then(|setup| flag(setup, "canAuthenticate"))
                == Some(false);
        let fields = row
            .definition()
            .map_or(&[][..], |driver| driver.environment);
        if account.is_none() && installs.is_empty() && !uses_key && fields.is_empty() {
            return None;
        }
        let mut section = SettingsSection::new("instance-setup", copy::SETUP);
        for install in installs {
            section = section.child(install);
        }
        if let Some(account) = account {
            section = section.child(account);
        }
        if uses_key && self.can_manage {
            section = section.child(
                SettingsRow::new("instance-cursor", copy::CURSOR_ACCOUNT)
                    .description(copy::CURSOR_ACCOUNT_DESCRIPTION),
            );
        }
        for field in fields {
            section = section.child(self.key_row(row, field, window, cx));
        }
        Some(section)
    }

    /// An API key with a field of its own. What is saved never comes back from the server.
    fn key_row(
        &mut self,
        row: &Row,
        field: &'static EnvironmentField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let locked = rules::locked(self.config(), &row.driver, "environment")
            || rules::locked(
                self.config(),
                &row.driver,
                &format!("environment.{}", field.name),
            );
        let disabled = !self.can_manage || locked;
        let saved = rules::has_variable(row, field.name);
        let id = row.id.clone();
        let state = self.form.text(
            format!("instance-{id}-key-{}-{saved}", field.name),
            TextField::secret(if saved {
                copy::SAVED_SECRET
            } else {
                field.placeholder
            }),
            window,
            cx,
            move |this, value, _, cx| {
                let value = value.trim();
                if !value.is_empty() {
                    this.edit(
                        &id,
                        |row| rules::with_variable(row, field.name, Some((value, true))),
                        cx,
                    );
                }
            },
        );
        let id = row.id.clone();
        let mut control = div().flex().items_center().gap_1().child(row_input(
            format!("instance-key-{}", field.name),
            state,
            field.label,
            disabled,
        ));
        if saved && !disabled {
            control = control.child(
                IconButton::new(
                    format!("instance-key-clear-{}", field.name),
                    IconName::Close,
                )
                .label(format!("Clear {}", field.label))
                .tooltip(format!("Clear {}", field.label))
                .variant(ButtonVariant::GhostDestructive)
                .size(ButtonSize::IconXs)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.edit(&id, |row| rules::with_variable(row, field.name, None), cx);
                })),
            );
        }
        let mut result = SettingsRow::new(format!("instance-key-row-{}", field.name), field.label)
            .description(field.description)
            .control(control);
        if locked {
            result = result.managed(true, Some(rules::managed_by(self.config())));
        }
        result
    }

    fn runtime_section(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<SettingsSection> {
        let Some(driver) = row.definition() else {
            return Some(
                SettingsSection::new("instance-runtime", copy::RUNTIME).child(
                    SettingsRow::new("instance-driver", copy::DRIVER).description(format!(
                        "This instance uses {}, which is not available in this build. Its configuration is preserved.",
                        row.driver
                    )),
                ),
            );
        };
        let mut fields = config_fields(driver, row.config());
        let managed = super::setup::is_managed_codex(row);
        if managed {
            fields
                .retain(|field| !matches!(field.key, "binaryPath" | "homePath" | "shadowHomePath"));
        }
        if fields.is_empty() && !managed {
            return None;
        }
        let mut section = SettingsSection::new("instance-runtime", copy::RUNTIME);
        if managed {
            for path in self.managed_paths(row) {
                section = section.child(path);
            }
        }
        for field in fields {
            section = section.child(self.config_row(row, field, window, cx));
        }
        Some(section)
    }

    fn set_config(&mut self, id: &str, field: &ConfigField, value: &str, cx: &mut Context<Self>) {
        let Some(row) = self.row(id) else {
            return;
        };
        match rules::with_config(row.config(), field, value) {
            Some(config) => {
                let next = rules::with_field(&row.instance, "config", config);
                self.save_instance(&row, next, cx);
            }
            None => {
                self.form.forget(&format!("instance-{id}-config-"));
                self.notice = Some(Notice::error(field.label, copy::COMPACT_WINDOW_ERROR));
                cx.notify();
            }
        }
    }

    fn config_row(
        &mut self,
        row: &Row,
        field: ConfigField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let locked = rules::locked(self.config(), &row.driver, &format!("config.{}", field.key));
        let disabled = !self.can_manage || locked;
        let id = row.id.clone();
        let stored = text(row.config(), field.key).unwrap_or_default();
        let key = format!("instance-{id}-config-{}", field.key);
        let element = format!("config-{}", field.key);
        let commit =
            move |this: &mut Self, value: String, _: &mut Window, cx: &mut Context<Self>| {
                this.set_config(&id, &field, &value, cx);
            };
        let control = match field.control {
            Control::Text => {
                let input = TextField::new(stored.to_owned(), field.placeholder);
                let state = self.form.text(key, input, window, cx, commit);
                row_input(element, state, field.label, disabled)
            }
            Control::Secret => {
                // The server answers with a marker or nothing for a saved secret, never its text.
                let saved = row
                    .config()
                    .get(field.key)
                    .is_some_and(|value| !value.is_null() && value.as_str() != Some(""));
                let input = TextField::secret(if saved {
                    copy::SAVED_SECRET
                } else {
                    field.placeholder
                });
                let state = self
                    .form
                    .text(format!("{key}-{saved}"), input, window, cx, commit);
                let id = row.id.clone();
                row_input(element, state, field.label, disabled)
                    .flex()
                    .items_center()
                    .when(saved && !disabled, |it| {
                        it.child(
                            IconButton::new(format!("config-clear-{}", field.key), IconName::Close)
                                .label(format!("Clear {}", field.label))
                                .variant(ButtonVariant::GhostDestructive)
                                .size(ButtonSize::IconXs)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_config(&id, &field, "", cx);
                                })),
                        )
                    })
            }
            Control::Select(choices) => {
                let options = choices
                    .iter()
                    .map(|(value, label)| SelectOption::new(*value, *label))
                    .collect();
                let selected = if stored.is_empty() {
                    default_choice(field.key)
                } else {
                    stored
                };
                let state = self.form.select(key, options, selected, window, cx, commit);
                div().w(px(240.)).child(
                    Select::new(element, state)
                        .size(SelectSize::Sm)
                        .disabled(disabled)
                        .aria_label(field.label),
                )
            }
        };
        let mut result =
            SettingsRow::new(format!("config-row-{}", field.key), field.label).control(control);
        if !field.description.is_empty() {
            result = result.description(field.description);
        }
        if locked {
            result = result.managed(true, Some(rules::managed_by(self.config())));
        }
        result
    }

    fn add_variable(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.selected_row() else {
            return;
        };
        let name = self.form.value("variable-new-name", cx).trim().to_owned();
        let value = self.form.value("variable-new-value", cx);
        let error = if !rules::is_variable_name(&name) {
            copy::VARIABLE_NAME_ERROR
        } else if rules::has_variable(&row, &name) {
            copy::VARIABLE_TAKEN
        } else {
            self.adding_variable = false;
            self.form.forget("variable-new-");
            let next = rules::with_variable(&row, &name, Some((&value, !self.variable_is_plain)));
            return self.save_instance(&row, next, cx);
        };
        self.notice = Some(Notice::error(copy::ADD_VARIABLE, error));
        cx.notify();
    }

    fn variables_section(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let whole = rules::locked(self.config(), &row.driver, "environment");
        let disabled = !self.can_manage || whole;
        let variables = rules::variables(row);
        let mut heading = SettingsRow::new("instance-variables", copy::VARIABLES)
            .description(copy::VARIABLES_DESCRIPTION);
        if whole {
            heading = heading.managed(true, Some(rules::managed_by(self.config())));
        } else if !disabled && !self.adding_variable {
            heading = heading.control(
                Button::new("variable-add")
                    .icon(IconName::Plus)
                    .label(copy::ADD_VARIABLE)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.adding_variable = true;
                        this.variable_is_plain = false;
                        cx.notify();
                    })),
            );
        }
        let shows_hint = !variables.is_empty() || self.adding_variable;
        let mut section =
            SettingsSection::new("instance-environment", copy::ENVIRONMENT).child(heading);
        for variable in variables {
            let locked = rules::locked(
                self.config(),
                &row.driver,
                &format!("environment.{}", variable.name),
            );
            section = section.child(self.variable_row(row, variable, disabled, locked, window, cx));
        }
        if self.adding_variable && !disabled {
            section = section.child(self.new_variable(window, cx));
        }
        if shows_hint {
            section = section.child(
                div()
                    .px_4()
                    .pb_3()
                    .text_size(self.theme.typography.text_2xs)
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::SENSITIVE_HINT),
            );
        }
        section
    }

    fn variable_row(
        &mut self,
        row: &Row,
        variable: rules::Variable,
        disabled: bool,
        locked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let name = variable.name;
        let result = SettingsRow::new(format!("variable-{name}"), name.clone()).description(
            if variable.sensitive {
                copy::SENSITIVE
            } else {
                copy::PLAIN_TEXT
            },
        );
        if locked {
            return result.managed(true, Some(rules::managed_by(self.config())));
        }
        let field = if variable.sensitive {
            TextField::secret(copy::SAVED_SECRET)
        } else {
            TextField::new(variable.value, copy::VALUE)
        };
        let (id, key, sensitive) = (row.id.clone(), name.clone(), variable.sensitive);
        let state = self.form.text(
            format!("instance-{id}-variable-{name}-{sensitive}"),
            field,
            window,
            cx,
            move |this, value, _, cx| {
                if !sensitive || !value.is_empty() {
                    this.edit(
                        &id,
                        |row| rules::with_variable(row, &key, Some((&value, sensitive))),
                        cx,
                    );
                }
            },
        );
        let id = row.id.clone();
        let label = format!("Environment variable value {name}");
        let remove = format!("Remove environment variable {name}");
        result.control(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(row_input(
                    format!("variable-value-{name}"),
                    state,
                    label,
                    disabled,
                ))
                .child(
                    IconButton::new(format!("variable-remove-{name}"), IconName::Close)
                        .label(remove.clone())
                        .tooltip(remove)
                        .variant(ButtonVariant::GhostDestructive)
                        .size(ButtonSize::IconXs)
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.edit(&id, |row| rules::with_variable(row, &name, None), cx);
                        })),
                ),
        )
    }

    fn new_variable(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let plain = self.variable_is_plain;
        let name = self.form.draft(
            "variable-new-name",
            TextField::new("", copy::VARIABLE_NAME),
            window,
            cx,
            |this, _, cx| this.add_variable(cx),
        );
        let field = if plain {
            TextField::new("", copy::VALUE)
        } else {
            TextField::secret(copy::VALUE)
        };
        let value = self
            .form
            .draft("variable-new-value", field, window, cx, |this, _, cx| {
                this.add_variable(cx)
            });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_4()
            .py_3()
            .child(row_input("variable-new-name", name, copy::VARIABLE_NAME, false).w(px(200.)))
            .child(row_input("variable-new-value", value, copy::VALUE, false).w(px(200.)))
            .child(
                Switch::new("variable-new-sensitive")
                    .label(copy::SENSITIVE)
                    .checked(!plain)
                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                        this.variable_is_plain = !on;
                        this.form.forget("variable-new-value");
                        cx.notify();
                    })),
            )
            .child(
                Button::new("variable-new-save")
                    .label(copy::ADD)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.add_variable(cx))),
            )
            .child(
                Button::new("variable-new-cancel")
                    .label(copy::CANCEL)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.adding_variable = false;
                        this.form.forget("variable-new-");
                        cx.notify();
                    })),
            )
    }
}
