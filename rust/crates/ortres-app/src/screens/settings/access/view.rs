//! The Access page, built from the shared settings controls.

use gpui_kit::component::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::*;
use serde_json::json;

use super::{AccessModel, ClientSession, LoadState, OnAction, SharingLink, copy};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Dialog, InputField, InputSize,
    SettingsPageContainer, SettingsRow, SettingsSection,
};

pub struct AccessScreen {
    theme: Theme,
    model: AccessModel,
    on_action: OnAction,
    /// The label field of the "Create pairing link" dialog, while it is open.
    creating: Option<Entity<InputState>>,
    /// The pairing link whose value is shown in a dialog.
    revealed: Option<String>,
}

fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

/// The header's words for who has access, as `summarizeAuthorizedClients` puts them.
pub(super) fn summary(clients: usize, links: usize) -> String {
    let mut words = counted(clients, "client");
    if links > 0 {
        words = format!("{words} · {}", counted(links, "pairing link"));
    }
    words
}

/// An ISO timestamp down to the minute.
pub(super) fn minute(timestamp: &str) -> String {
    timestamp
        .chars()
        .take(16)
        .collect::<String>()
        .replace('T', " ")
}

impl AccessScreen {
    pub fn new(theme: Theme, model: AccessModel, on_action: OnAction) -> Self {
        Self {
            theme,
            model,
            on_action,
            creating: None,
            revealed: None,
        }
    }

    pub fn model(&self) -> &AccessModel {
        &self.model
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        variant: ButtonVariant,
        disabled: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .label(label)
            .variant(variant)
            .size(ButtonSize::Xs)
            .disabled(disabled)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                on_click(this, window, cx);
                cx.notify();
            }))
    }

    /// A button that sends one action.
    fn action(
        &self,
        id: String,
        label: &'static str,
        variant: ButtonVariant,
        action: serde_json::Value,
        cx: &mut Context<Self>,
    ) -> Button {
        self.button(
            SharedString::from(id),
            label,
            variant,
            !self.model.can_mutate(),
            move |this, _, _| this.model.mutate(action.clone(), &this.on_action),
            cx,
        )
    }

    fn dot(&self, color: Hsla) -> Div {
        div().size(rems(0.5)).rounded_full().bg(color)
    }

    fn link_row(&self, link: &SharingLink, cx: &mut Context<Self>) -> SettingsRow {
        let id = link.id.clone();
        let show = self.button(
            SharedString::from(format!("access-show-{id}")),
            if link.url.is_empty() {
                copy::SHOW_CODE
            } else {
                copy::SHOW_LINK
            },
            ButtonVariant::Outline,
            false,
            move |this, _, _| this.revealed = Some(id.clone()),
            cx,
        );
        let revoke = self.action(
            format!("access-revoke-pairing-{}", link.id),
            copy::REVOKE,
            ButtonVariant::DestructiveOutline,
            json!({ "type": "revokePairingLink", "id": link.id }),
            cx,
        );
        SettingsRow::new(format!("access-link-{}", link.id), link.label.clone())
            .title_suffix(self.dot(self.theme.colors.warning))
            .description(counted(link.scopes.len(), "scope"))
            .control(div().flex().gap_2().child(show).child(revoke))
    }

    fn session_row(&self, session: &ClientSession, cx: &mut Context<Self>) -> SettingsRow {
        let colors = &self.theme.colors;
        let dot = self.dot(if session.current || session.connected {
            colors.success
        } else {
            colors.muted_foreground.opacity(0.3)
        });
        let mut title = div().flex().items_center().gap_1p5().child(dot);
        if session.current {
            title = title.child(
                Badge::new(
                    SharedString::from(format!("access-this-{}", session.id)),
                    copy::THIS_DEVICE,
                )
                .variant(BadgeVariant::Outline),
            );
        }
        let row = SettingsRow::new(
            format!("access-session-{}", session.id),
            session.label.clone(),
        )
        .title_suffix(title)
        .description(counted(session.scopes.len(), "scope"));
        if session.current {
            return row;
        }
        row.control(self.action(
            format!("access-revoke-session-{}", session.id),
            copy::REVOKE,
            ButtonVariant::DestructiveOutline,
            json!({ "type": "revokeClientSession", "id": session.id }),
            cx,
        ))
    }

    fn clients_section(&self, cx: &mut Context<Self>) -> SettingsSection {
        let others = self.model.sessions.iter().any(|session| !session.current);
        let revoke_others = self.button(
            "access-revoke-others",
            copy::REVOKE_OTHERS,
            ButtonVariant::DestructiveOutline,
            !self.model.can_mutate() || !others,
            |this, _, _| {
                this.model
                    .mutate(json!({ "type": "revokeOtherClients" }), &this.on_action);
            },
            cx,
        );
        let create = self.button(
            "access-create-link",
            copy::CREATE_LINK,
            ButtonVariant::Default,
            !self.model.can_mutate(),
            |this, window, cx| {
                this.model.draft_read_only = false;
                this.creating = Some(cx.new(|cx| {
                    InputState::new(window, cx).placeholder(copy::CLIENT_LABEL_PLACEHOLDER)
                }));
            },
            cx,
        );
        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(summary(
                        self.model.sessions.len(),
                        self.model.pairing_links.len(),
                    )),
            )
            .child(revoke_others)
            .child(create);
        let mut section =
            SettingsSection::new("access-clients", copy::AUTHORIZED_CLIENTS).header_action(header);
        for link in &self.model.pairing_links {
            section = section.child(self.link_row(link, cx));
        }
        for session in &self.model.sessions {
            section = section.child(self.session_row(session, cx));
        }
        if self.model.pairing_links.is_empty() && self.model.sessions.is_empty() {
            section = section.child(
                div()
                    .px_4()
                    .py_3()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::NO_LINKS),
            );
        }
        section
    }

    fn connect_section(&self, cx: &mut Context<Self>) -> SettingsSection {
        let mut section = SettingsSection::new("access-connect", copy::CONNECT_DEVICES);
        for request in &self.model.connect_requests {
            let deny = self.action(
                format!("access-deny-{}", request.id),
                copy::DENY,
                ButtonVariant::DestructiveOutline,
                json!({ "type": "denyConnectDevice", "id": request.id }),
                cx,
            );
            let approve = self.action(
                format!("access-approve-{}", request.id),
                copy::APPROVE,
                ButtonVariant::Default,
                json!({ "type": "approveConnectDevice", "id": request.id }),
                cx,
            );
            section = section.child(
                SettingsRow::new(
                    format!("access-request-{}", request.id),
                    format!(
                        "{} · {}",
                        copy::WAITING_FOR_APPROVAL,
                        request.verification_code
                    ),
                )
                .description(format!("{}. {}", request.client, copy::APPROVE_ONLY_IF))
                .control(div().flex().gap_2().child(deny).child(approve)),
            );
        }
        for device in &self.model.connect_devices {
            let revoke = self.action(
                format!("access-revoke-device-{}", device.id),
                copy::REVOKE,
                ButtonVariant::DestructiveOutline,
                json!({ "type": "revokeConnectDevice", "id": device.id }),
                cx,
            );
            section = section.child(
                SettingsRow::new(
                    format!("access-device-{}", device.id),
                    device.client.clone(),
                )
                .description(format!(
                    "{} · {} {}",
                    device.verification_code,
                    copy::TRUSTED_SINCE,
                    minute(&device.approved_at)
                ))
                .control(revoke),
            );
        }
        section
    }

    fn create_dialog(&self, input: Entity<InputState>, cx: &mut Context<Self>) -> Dialog {
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.creating = None;
                cx.notify();
            }
        });
        let permission = |id: &'static str, label, read_only: bool, cx: &mut Context<Self>| {
            let variant = if self.model.draft_read_only == read_only {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Outline
            };
            self.button(
                id,
                label,
                variant,
                false,
                move |this, _, _| this.model.draft_read_only = read_only,
                cx,
            )
        };
        let read_only = permission("access-read-only", copy::READ_ONLY, true, cx);
        let standard = permission("access-standard", copy::STANDARD, false, cx);
        let body = div()
            .px_6()
            .pb_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(div().text_xs().child(copy::CLIENT_LABEL))
                    .child(
                        InputField::new("access-client-label", input.clone())
                            .size(InputSize::Sm)
                            .aria_label(copy::CLIENT_LABEL),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .text_xs()
                            .child(copy::PERMISSIONS)
                            .child(
                                div()
                                    .text_color(self.theme.colors.muted_foreground)
                                    .child(copy::PERMISSIONS_DESCRIPTION),
                            ),
                    )
                    .child(div().flex().gap_1().child(read_only).child(standard)),
            );
        let cancel = self.button(
            "access-create-cancel",
            copy::CANCEL,
            ButtonVariant::Outline,
            false,
            |this, _, _| this.creating = None,
            cx,
        );
        let create = self.button(
            "access-create-confirm",
            copy::CREATE_LINK,
            ButtonVariant::Default,
            !self.model.can_mutate(),
            move |this, _, cx| {
                let label = input.read(cx).value().trim().to_owned();
                let read_only = this.model.draft_read_only;
                this.model.mutate(
                    json!({ "type": "createPairingLink", "label": label, "readOnly": read_only }),
                    &this.on_action,
                );
                this.creating = None;
            },
            cx,
        );
        Dialog::new("access-create-dialog")
            .open(true)
            .title(copy::CREATE_PAIRING_LINK)
            .description(copy::CREATE_PAIRING_LINK_DESCRIPTION)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .child(body)
            .footer(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(cancel)
                    .child(create),
            )
    }

    fn reveal_dialog(&self, link: &SharingLink, cx: &mut Context<Self>) -> Dialog {
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open {
                this.revealed = None;
                cx.notify();
            }
        });
        let (title, value) = if link.url.is_empty() {
            (copy::PAIRING_CODE, link.code.clone())
        } else {
            (copy::PAIRING_LINK, link.url.clone())
        };
        let done = self.button(
            "access-reveal-done",
            copy::DONE,
            ButtonVariant::Outline,
            false,
            |this, _, _| this.revealed = None,
            cx,
        );
        let code = link.code.clone();
        let copy_code = self.button(
            "access-reveal-copy",
            copy::COPY_CODE,
            ButtonVariant::Outline,
            code.is_empty(),
            move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(code.clone())),
            cx,
        );
        Dialog::new("access-reveal-dialog")
            .open(true)
            .title(title)
            .on_open_change(move |open, window, cx| close(&open, window, cx))
            .child(div().px_6().pb_4().text_sm().child(value))
            .footer(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(done)
                    .child(copy_code.icon(IconName::Copy)),
            )
    }
}

impl Render for AccessScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let notice = match self.model.state {
            LoadState::Loading => Some(copy::LOADING),
            LoadState::Failed => Some(copy::FAILED),
            LoadState::Disconnected => Some(copy::DISCONNECTED),
            LoadState::NoPermission => Some(copy::NO_PERMISSION),
            LoadState::Ready => None,
        };
        let mut page = SettingsPageContainer::new("settings-access-page");
        match notice {
            Some(notice) => {
                page = page.child(
                    div()
                        .text_sm()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(notice),
                );
            }
            None => {
                page = page.child(self.clients_section(cx));
                if !self.model.connect_requests.is_empty() || !self.model.connect_devices.is_empty()
                {
                    page = page.child(self.connect_section(cx));
                }
            }
        }
        let dialog = match (&self.creating, &self.revealed) {
            (Some(input), _) => Some(self.create_dialog(input.clone(), cx)),
            (None, Some(id)) => self
                .model
                .pairing_links
                .iter()
                .find(|link| link.id == *id)
                .map(|link| self.reveal_dialog(link, cx)),
            (None, None) => None,
        };
        let mut root = div().relative().size_full().child(
            div()
                .id("settings-access")
                .size_full()
                .overflow_y_scroll()
                .bg(self.theme.colors.background)
                .text_color(self.theme.colors.foreground)
                .child(page),
        );
        if let Some(dialog) = dialog {
            root = root.child(dialog);
        }
        root
    }
}
