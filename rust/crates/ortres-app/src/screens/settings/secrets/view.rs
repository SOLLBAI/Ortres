//! The Secrets page, built from the shared settings controls.

use gpui_kit::component::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::*;

use super::{
    ClassifiedSecretProvider, OnAction, RemoveTarget, SecretDialog, SecretProviderEntry,
    SecretProviderTarget, SecretsModel, SecretsScreenState, classify_secret_provider, copy,
};
use crate::theme::Theme;
use crate::ui::{
    AlertDialog, Button, ButtonSize, ButtonVariant, Dialog, InputField, InputSize,
    SettingsPageContainer, SettingsRow, SettingsSection,
};

pub struct SecretsScreen {
    theme: Theme,
    model: SecretsModel,
    on_action: OnAction,
    /// The name and account fields of the open provider dialog.
    fields: Option<(Entity<InputState>, Entity<InputState>)>,
}

impl SecretsScreen {
    pub fn new(theme: Theme, model: SecretsModel, on_action: OnAction) -> Self {
        Self {
            theme,
            model,
            on_action,
            fields: None,
        }
    }

    pub fn model(&self) -> &SecretsModel {
        &self.model
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        variant: ButtonVariant,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .variant(variant)
            .size(ButtonSize::Xs)
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    on_click(this, cx);
                    cx.notify();
                }),
            )
    }

    fn muted(&self, text: impl Into<SharedString>) -> Div {
        div()
            .px_4()
            .py_3()
            .text_sm()
            .text_color(self.theme.colors.muted_foreground)
            .child(text.into())
    }

    fn provider(
        &self,
        entry: &SecretProviderEntry,
        read_only: bool,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let supported = matches!(
            classify_secret_provider(&entry.config),
            ClassifiedSecretProvider::OnePassword { .. }
        );
        let mut row = SettingsRow::new(
            format!("secret-provider-{}", entry.id),
            entry.config.label.clone(),
        );
        if supported {
            let account = self.model.account_display(entry).unwrap_or_default();
            let revealed = self.model.is_account_revealed(&entry.id);
            let id = entry.id.clone();
            let toggle = Button::new(SharedString::from(format!("secret-account-{}", entry.id)))
                .label(account)
                .aria_label(copy::TOGGLE_ACCOUNT_VISIBILITY)
                .tooltip(if revealed {
                    copy::CLICK_TO_HIDE_ACCOUNT
                } else {
                    copy::CLICK_TO_REVEAL_ACCOUNT
                })
                .variant(ButtonVariant::GhostMuted)
                .size(ButtonSize::Xs)
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        this.model.toggle_account_reveal(&id);
                        cx.notify();
                    }),
                );
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(format!("{} ·", copy::ONE_PASSWORD_LABEL))
                    .child(toggle),
            );
        } else {
            row = row.description(copy::UNSUPPORTED_PROVIDER.replace("{kind}", &entry.config.kind));
        }
        if read_only {
            return row;
        }
        let mut control = div().flex().items_center().gap_1();
        if supported {
            let id = entry.id.clone();
            control = control.child(self.button(
                SharedString::from(format!("secret-edit-{}", entry.id)),
                copy::EDIT,
                ButtonVariant::Ghost,
                move |this, _| {
                    this.fields = None;
                    this.model.open_edit(&id);
                },
                cx,
            ));
        }
        let id = entry.id.clone();
        control = control.child(self.button(
            SharedString::from(format!("secret-remove-{}", entry.id)),
            copy::REMOVE,
            ButtonVariant::Ghost,
            move |this, _| this.model.request_remove(&id),
            cx,
        ));
        row.control(control)
    }

    fn providers(&self, read_only: bool, cx: &mut Context<Self>) -> SettingsSection {
        let mut section = SettingsSection::new("secret-providers", copy::SECRET_PROVIDERS);
        let Some(environment) = self.model.environment() else {
            return section;
        };
        if !read_only {
            let add = self
                .button(
                    "secret-add-provider",
                    copy::ADD_PROVIDER,
                    ButtonVariant::Outline,
                    |this, _| {
                        this.fields = None;
                        this.model.open_add();
                    },
                    cx,
                )
                .icon(IconName::Plus);
            section = section.header_action(add);
        }
        if environment.project_scoped {
            section = section.child(
                div()
                    .px_4()
                    .pt_3()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::PROJECT_SCOPED_NOTE),
            );
        }
        if environment.providers.is_empty() {
            return section.child(
                SettingsRow::new("secret-no-providers", copy::NO_SECRET_PROVIDERS)
                    .description(copy::NO_SECRET_PROVIDERS_DESCRIPTION),
            );
        }
        for entry in &environment.providers {
            section = section.child(self.provider(entry, read_only, cx));
        }
        section
    }

    fn provider_dialog(
        &mut self,
        dialog: &SecretDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Dialog {
        let (name, account) = self
            .fields
            .get_or_insert_with(|| {
                let mut field = |value: &str, placeholder: &'static str| {
                    let value = value.to_owned();
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(placeholder)
                            .default_value(value)
                    })
                };
                (
                    field(&dialog.draft.name, copy::NAME_PLACEHOLDER),
                    field(&dialog.draft.account, copy::ACCOUNT_PLACEHOLDER),
                )
            })
            .clone();
        let typed = (
            name.read(cx).value().to_string(),
            account.read(cx).value().to_string(),
        );
        self.model.patch_draft(|draft| {
            draft.name = typed.0;
            draft.account = typed.1;
        });
        let issues = self.model.visible_dialog_issues();
        let field = |id: &'static str,
                     label: &'static str,
                     input: Entity<InputState>,
                     issue: Option<String>| {
            let mut column = div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(div().text_xs().child(label))
                .child(
                    InputField::new(id, input)
                        .size(InputSize::Sm)
                        .invalid(issue.is_some())
                        .aria_label(label),
                );
            if let Some(issue) = issue {
                column = column.child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.destructive)
                        .child(issue),
                );
            }
            column
        };
        let body = div()
            .px_6()
            .pb_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(field("secret-name", copy::NAME, name, issues.name))
            .child(field(
                "secret-account",
                copy::ACCOUNT,
                account,
                issues.account,
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::ACCOUNT_HELP),
            );
        let (title, save_label) = match &dialog.target {
            SecretProviderTarget::Add => (copy::ADD_ONE_PASSWORD.to_owned(), copy::ADD_PROVIDER),
            SecretProviderTarget::Edit(_) => (
                copy::EDIT_PROVIDER.replace(
                    "{label}",
                    dialog.existing_label.as_deref().unwrap_or_default(),
                ),
                copy::SAVE_CHANGES,
            ),
        };
        let cancel = self.button(
            "secret-dialog-cancel",
            copy::CANCEL,
            ButtonVariant::Outline,
            |this, _| this.model.close_dialog(),
            cx,
        );
        let save = self.button(
            "secret-dialog-save",
            save_label,
            ButtonVariant::Default,
            |this, _| this.model.save_dialog(&this.on_action),
            cx,
        );
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.model.close_dialog();
                cx.notify();
            }
        });
        Dialog::new("secret-provider-dialog")
            .open(true)
            .title(title)
            .description(
                copy::DIALOG_DESCRIPTION.replace("{environmentLabel}", &dialog.environment_label),
            )
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .child(body)
            .footer(div().flex().justify_end().gap_2().child(cancel).child(save))
    }

    fn remove_dialog(&self, target: &RemoveTarget, cx: &mut Context<Self>) -> AlertDialog {
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.model.cancel_remove();
                cx.notify();
            }
        });
        let confirm = cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
            this.model.confirm_remove(&this.on_action);
            cx.notify();
        });
        AlertDialog::new("secret-remove-dialog")
            .open(true)
            .title(copy::REMOVE_CONFIRM.replace("{label}", &target.label))
            .description(removal_words(target))
            .cancel_label(copy::CANCEL)
            .confirm_label(copy::REMOVE_PROVIDER)
            .destructive(true)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .on_confirm(confirm)
    }
}

/// What removing a provider unsets, one line for each thing that reads from it.
pub(super) fn removal_words(target: &RemoveTarget) -> String {
    if target.uses.is_empty() {
        return copy::NOTHING_READS.replace("{label}", &target.label);
    }
    let mut words = copy::THESE_READ.replace("{label}", &target.label);
    for usage in &target.uses {
        words.push('\n');
        words.push_str(&usage.label);
    }
    words
}

impl Render for SecretsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.model.state();
        let message = |text: String, this: &Self| {
            SettingsSection::new("secret-providers", copy::SECRET_PROVIDERS).child(this.muted(text))
        };
        let section = match &state {
            SecretsScreenState::Disconnected => {
                message(copy::CONNECT_DISCONNECTED.to_owned(), self)
            }
            SecretsScreenState::NeedsUpdate => {
                let label = self
                    .model
                    .environment()
                    .map(|environment| environment.label.clone())
                    .unwrap_or_default();
                message(
                    copy::UPDATE_NEEDED.replace("{environment.label}", &label),
                    self,
                )
            }
            SecretsScreenState::Loading => message(copy::LOADING.to_owned(), self),
            SecretsScreenState::Failed(error) => {
                let retry = self.button(
                    "secret-retry",
                    copy::RETRY,
                    ButtonVariant::Outline,
                    |this, _| this.model.refresh(&this.on_action),
                    cx,
                );
                SettingsSection::new("secret-providers", copy::SECRET_PROVIDERS)
                    .child(SettingsRow::new("secret-failed", error.clone()).control(retry))
            }
            SecretsScreenState::Loaded { read_only, .. } => self.providers(*read_only, cx),
        };
        let mut page = SettingsPageContainer::new("settings-secrets-page").child(section);
        if let Some(error) = &self.model.toast_error {
            page = page.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.destructive)
                    .child(error.clone()),
            );
        }
        let mut root = div().relative().size_full().child(
            div()
                .id("settings-secrets")
                .size_full()
                .overflow_y_scroll()
                .bg(self.theme.colors.background)
                .text_color(self.theme.colors.foreground)
                .child(page),
        );
        let editable = matches!(
            state,
            SecretsScreenState::Loaded {
                read_only: false,
                ..
            }
        );
        match self.model.dialog.clone().filter(|_| editable) {
            Some(dialog) => root = root.child(self.provider_dialog(&dialog, window, cx)),
            None => self.fields = None,
        }
        if let Some(target) = self.model.remove_target.clone().filter(|_| editable) {
            root = root.child(self.remove_dialog(&target, cx));
        }
        root
    }
}
