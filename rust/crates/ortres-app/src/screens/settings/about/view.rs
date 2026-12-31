//! The About and open-source notices pages, built from the shared settings controls.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::data::{Data, DataError};
use crate::live::commands::reason;
use crate::live::{self, Live};
use crate::screens::settings::connected::ready_config;
use crate::screens::settings::outbox::Outbox;

use super::{
    AboutAction, AboutModel, AccessState, LicenseEntry, LicensesState, OnAction, UNINSTALL_PHRASE,
    UninstallPlan, copy, format_license_bundles, third_party_license_entry_key,
};
use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Dialog, Failed, IconButton, InlineButton, InlineButtonTone,
    InputField, SettingsPageContainer, SettingsRow, SettingsSection, Spinner,
};

const APP_STORE_URL: &str = "https://apps.apple.com/us/app/t3-code-remote-claude-more/id6787819824";
const PLAY_STORE_URL: &str = "https://play.google.com/store/apps/details?id=com.t3tools.t3code";

pub struct AboutScreen {
    theme: Theme,
    model: AboutModel,
    on_action: OnAction,
    search: Option<(Entity<InputState>, Subscription)>,
    confirmation: Option<(Entity<InputState>, Subscription)>,
    /// Present in the running app; the pictures have none.
    server: Option<Server>,
}

struct Server {
    outbox: Outbox<AboutAction>,
    _live: Subscription,
}

/// The licence notices the server serves beside its web app.
async fn licenses(data: Arc<Data>) -> Result<Result<Value, String>, DataError> {
    let session = data.environment(None)?.session();
    let session = session.ok_or(DataError::NotConnected)?;
    let answer = session
        .http()
        .get(&["third-party-licenses.json"], &[], Duration::from_secs(30))
        .await;
    Ok(answer.map_err(|error| error.to_string()))
}

impl AboutScreen {
    pub fn new(theme: Theme, model: AboutModel, on_action: OnAction) -> Self {
        Self {
            theme,
            model,
            on_action,
            search: None,
            confirmation: None,
            server: None,
        }
    }

    /// The page of this app and of the server it is connected to.
    pub fn connected(cx: &mut Context<Self>) -> Self {
        let outbox: Outbox<AboutAction> = Outbox::default();
        let sink = outbox.clone();
        let mut screen = Self::new(
            Theme::installed(cx).clone(),
            // The app cannot update or remove itself yet.
            AboutModel::from_fixture(&json!({
                "version": env!("CARGO_PKG_VERSION"),
                "welcomeAvailable": true,
                "privacyUrl": copy::PRIVACY_POLICY_URL,
                "update": { "status": "unavailable" },
            })),
            Arc::new(move |action| sink.push(action)),
        );
        screen.server = Some(Server {
            outbox,
            _live: cx.observe_global::<Live>(|this, cx| {
                this.sync(cx);
                cx.notify();
            }),
        });
        screen.sync(cx);
        screen
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let policy = ready_config(cx).map(|config| config["managedPolicy"].clone());
        self.model.organization = policy.filter(Value::is_object).map(|policy| {
            let text = |key: &str| policy[key].as_str().map(str::to_owned);
            super::OrganizationPolicy {
                organization: text("organization").unwrap_or_default(),
                support_url: text("supportUrl"),
            }
        });
    }

    fn load_licenses(&mut self, cx: &mut Context<Self>) {
        self.model.licenses = LicensesState::Loading;
        live::run(cx, licenses, |this: &mut Self, answer, cx| {
            let answer = answer.map_err(|error| reason(&error));
            this.model.licenses = match answer
                .and_then(|answer| answer)
                .and_then(|manifest| super::decode_manifest(&manifest))
            {
                Ok(entries) => LicensesState::Loaded(entries),
                Err(error) => LicensesState::Failed(error),
            };
            cx.notify();
        });
    }

    /// Does what the model has asked for.
    fn flush(&mut self, cx: &mut Context<Self>) {
        let Some(actions) = self.server.as_ref().map(|server| server.outbox.take()) else {
            return;
        };
        for action in actions {
            match action {
                AboutAction::CopyVersion(version) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(version));
                }
                AboutAction::OpenLink(url) if url == "ortres://welcome" => {
                    crate::shell::navigate("/welcome", cx);
                }
                AboutAction::OpenLink(url) => cx.open_url(&url),
                AboutAction::ShowLicenses | AboutAction::RetryLicenses => {
                    if !matches!(self.model.licenses, LicensesState::Loaded(_)) {
                        self.load_licenses(cx);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn model(&self) -> &AboutModel {
        &self.model
    }

    fn emit(&self, action: AboutAction) {
        (self.on_action)(action);
    }

    /// An outline button for a row, as the web page has them.
    fn button(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> Button {
        Button::new(id)
            .label(label)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    on_click(this, cx);
                    this.flush(cx);
                    cx.notify();
                }),
            )
    }

    fn link_button(
        &self,
        id: &'static str,
        label: &'static str,
        url: String,
        cx: &mut Context<Self>,
    ) -> Button {
        self.button(id, label, cx, move |this, _| {
            this.model.open_link(url.clone(), &this.on_action);
        })
    }

    fn app(&self, cx: &mut Context<Self>) -> SettingsSection {
        let mut section = SettingsSection::new("about", copy::APP);
        if let Some(organization) = &self.model.organization {
            let mut row = SettingsRow::new("about-organization", copy::ORGANIZATION).description(
                copy::ORGANIZATION_DESCRIPTION
                    .replace("{organization}", &organization.organization),
            );
            if let Some(url) = organization.support_url.clone() {
                row = row.control(self.link_button("about-support", copy::GET_HELP, url, cx));
            }
            section = section.child(row);
        }
        let version = self.model.version.clone();
        let copy_version = InlineButton::new("about-version", version.clone())
            .tone(InlineButtonTone::Muted)
            .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                this.model.copy_version(&this.on_action);
                this.flush(cx);
            }));
        let update = self
            .button(
                "about-update",
                self.model.update_button_label(),
                cx,
                |this, _| this.model.click_update(&this.on_action),
            )
            .disabled(!self.model.update_button_enabled());
        let stores = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(self.link_button(
                "about-app-store",
                copy::IPHONE_AND_IPAD,
                APP_STORE_URL.to_owned(),
                cx,
            ))
            .child(self.link_button(
                "about-play-store",
                copy::ANDROID,
                PLAY_STORE_URL.to_owned(),
                cx,
            ));
        let mut version_row = SettingsRow::new("about-version-row", copy::VERSION)
            .title_suffix(copy_version)
            .description(self.model.update_description());
        if self.model.update.status != "unavailable" {
            version_row = version_row.control(update);
        }
        section = section.child(version_row).child(
            SettingsRow::new("about-mobile", copy::MOBILE_APP)
                .description(copy::MOBILE_APP_DESCRIPTION)
                .control(stores),
        );
        if self.model.welcome_available {
            let open = self.button("about-welcome", copy::OPEN, cx, |this, _| {
                this.emit(AboutAction::OpenLink("ortres://welcome".to_owned()));
            });
            section = section.child(
                SettingsRow::new("about-welcome-row", copy::WELCOME_PAGE)
                    .description(copy::WELCOME_DESCRIPTION)
                    .control(open),
            );
        }
        section
    }

    fn legal(&self, cx: &mut Context<Self>) -> SettingsSection {
        let privacy = self.link_button(
            "about-privacy",
            copy::VIEW_POLICY,
            self.model.privacy_url.clone(),
            cx,
        );
        let licenses = self.button("about-licenses", copy::VIEW_LICENSES, cx, |this, _| {
            this.model.show_licenses(&this.on_action);
        });
        SettingsSection::new("legal", copy::LEGAL)
            .child(
                SettingsRow::new("about-privacy-row", copy::PRIVACY_POLICY)
                    .description(copy::PRIVACY_DESCRIPTION)
                    .control(privacy),
            )
            .child(
                SettingsRow::new("about-licenses-row", copy::OPEN_SOURCE_LICENSES)
                    .description(copy::LICENSES_DESCRIPTION)
                    .control(licenses),
            )
    }

    fn danger(&self, cx: &mut Context<Self>) -> Option<SettingsSection> {
        self.model.uninstall_plan.as_ref()?;
        let uninstall = self
            .button("about-uninstall", copy::UNINSTALL, cx, |this, _| {
                this.confirmation = None;
                this.model.set_uninstall_open(true);
            })
            .icon(IconName::Delete)
            .variant(ButtonVariant::DestructiveOutline);
        Some(
            SettingsSection::new("danger", copy::DANGER).child(
                SettingsRow::new("about-uninstall-row", copy::UNINSTALL)
                    .description(copy::UNINSTALL_DESCRIPTION)
                    .control(uninstall),
            ),
        )
    }

    fn uninstall_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Dialog> {
        if !self.model.uninstall_open {
            return None;
        }
        let plan = self.model.uninstall_plan.clone()?;
        let input = match &self.confirmation {
            Some((input, _)) => input.clone(),
            None => {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(UNINSTALL_PHRASE));
                let subscription = cx.subscribe(&input, |this, input, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.model.uninstall_text = input.read(cx).value().to_string();
                        cx.notify();
                    }
                });
                self.confirmation = Some((input.clone(), subscription));
                input
            }
        };
        let running = self.model.uninstall_running;
        let cancel = self
            .button("about-uninstall-cancel", copy::CANCEL, cx, |this, _| {
                this.model.set_uninstall_open(false);
            })
            .disabled(running);
        let confirm = self
            .button(
                "about-uninstall-confirm",
                if running {
                    copy::UNINSTALLING
                } else {
                    copy::UNINSTALL_COMPLETELY
                },
                cx,
                |this, _| this.model.confirm_uninstall(&this.on_action),
            )
            .variant(ButtonVariant::Destructive)
            .disabled(running || !self.model.uninstall_confirmed());
        let listener = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            this.model.set_uninstall_open(*open);
            cx.notify();
        });
        Some(
            Dialog::new("about-uninstall-dialog")
                .open(true)
                .show_close_button(false)
                .title(copy::UNINSTALL_TITLE)
                .description(copy::UNINSTALL_BODY)
                .on_open_change(move |open, window, cx| listener(&open, window, cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .px_6()
                        .pb_4()
                        .child(self.removal_list(&plan, cx))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(copy::TYPE_TO_CONFIRM.replace("{phrase}", UNINSTALL_PHRASE)),
                        )
                        .child(
                            InputField::new("about-uninstall-text", input)
                                .disabled(running)
                                .aria_label(
                                    copy::TYPE_TO_CONFIRM.replace("{phrase}", UNINSTALL_PHRASE),
                                ),
                        ),
                )
                .footer(
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(cancel)
                        .child(confirm),
                ),
        )
    }

    fn removal_list(&self, plan: &UninstallPlan, cx: &App) -> Div {
        let items = plan
            .has_background_service
            .then(|| copy::BACKGROUND_SERVICE.to_owned())
            .into_iter()
            .chain(
                plan.cli_command_path
                    .as_ref()
                    .map(|path| copy::CLI_COMMAND.replace("{path}", path)),
            )
            .chain(plan.paths.iter().cloned());
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(copy::ITEMS_TO_REMOVE),
            )
            .child(
                div()
                    .id("about-uninstall-items")
                    .max_h(px(176.))
                    .overflow_y_scroll()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().muted.opacity(0.4))
                    .p(px(10.))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_xs()
                    .children(items.map(|item| div().child(item))),
            )
            .when(!plan.is_packaged, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(copy::DEVELOPMENT_MODE),
                )
            })
    }

    fn license_header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let count = div()
            .text_xs()
            .text_color(self.theme.colors.muted_foreground)
            .child(self.model.license_count_label());
        let row = div().flex().items_center().gap_2().child(count);
        if !self.model.search_open {
            return row.child(
                IconButton::new("licenses-search", IconName::Search)
                    .label(copy::SEARCH_OPEN_SOURCE_LICENSES)
                    .tooltip(copy::SEARCH_LICENSES)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::IconMicro)
                    .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                        this.model.open_search(&this.on_action);
                        cx.notify();
                    })),
            );
        }
        let input = match &self.search {
            Some((input, _)) => input.clone(),
            None => {
                let query = self.model.query.clone();
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(copy::SEARCH_LICENSES)
                        .default_value(query)
                });
                input.update(cx, |input, cx| input.focus(window, cx));
                let subscription = cx.subscribe(&input, |this, input, event, cx| {
                    let query = input.read(cx).value().to_string();
                    match event {
                        InputEvent::Change => this.model.set_query(query, &this.on_action),
                        InputEvent::Blur if query.is_empty() => {
                            this.model.escape_search(&this.on_action);
                            this.search = None;
                        }
                        _ => return,
                    }
                    cx.notify();
                });
                self.search = Some((input.clone(), subscription));
                input
            }
        };
        row.child(div().w(px(176.)).child(
            InputField::new("licenses-query", input).aria_label(copy::SEARCH_OPEN_SOURCE_LICENSES),
        ))
    }

    fn license_entry(&self, entry: LicenseEntry, cx: &mut Context<Self>) -> Div {
        let key = third_party_license_entry_key(&entry);
        let open = self.model.open_entry.as_deref() == Some(key.as_str());
        let muted = self.theme.colors.muted_foreground;
        let trigger = div()
            .id(SharedString::from(format!("license-{key}")))
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(10.))
            .min_h_9()
            .px_4()
            .cursor_pointer()
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .small()
                .text_color(muted),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(entry.name.clone()),
                    )
                    .children(entry.version.clone().map(|version| {
                        div().flex_none().text_xs().text_color(muted).child(version)
                    })),
            )
            .child(div().flex_none().text_xs().text_color(muted).child(format!(
                "{} · {}",
                entry.license,
                format_license_bundles(&entry.bundles)
            )))
            .on_click(cx.listener({
                let key = key.clone();
                move |this, _: &ClickEvent, _: &mut Window, cx| {
                    this.model.toggle_license(key.clone(), &this.on_action);
                    cx.notify();
                }
            }));
        let source = entry.source_url.map(|url| {
            div().flex_none().pr_4().child(
                IconButton::new(format!("license-source-{key}"), IconName::ExternalLink)
                    .label(copy::VIEW_PROJECT_SOURCE.replace("{name}", &entry.name))
                    .tooltip(copy::PROJECT_SOURCE)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::IconMicro)
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                            this.emit(AboutAction::OpenLink(url.clone()));
                            this.flush(cx);
                        }),
                    ),
            )
        });
        div()
            .child(div().flex().items_center().child(trigger).children(source))
            .when(open, |this| {
                this.child(
                    div()
                        .px_10()
                        .pt_1()
                        .pb_4()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(entry.notice_text),
                )
            })
    }

    fn licenses(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsPageContainer {
        let back = self
            .button("licenses-back", copy::ABOUT, cx, |this, _| {
                this.search = None;
                this.model.show_about(&this.on_action);
            })
            .icon(IconName::ArrowLeft)
            .variant(ButtonVariant::Ghost);
        let mut section = SettingsSection::new("licenses", copy::THIRD_PARTY_NOTICES);
        let muted = self.theme.colors.muted_foreground;
        if matches!(self.model.licenses, LicensesState::Loaded(_)) {
            section = section.header_action(self.license_header(window, cx));
            let entries = self.model.filtered_licenses();
            if entries.is_empty() {
                section = section.child(
                    div()
                        .px_4()
                        .py_5()
                        .text_sm()
                        .text_color(muted)
                        .child(copy::NO_MATCHING_LICENSES),
                );
            }
            for entry in entries {
                section = section.child(self.license_entry(entry, cx));
            }
        } else if let LicensesState::Failed(reason) = &self.model.licenses {
            section = section.child(
                Failed::new("licenses-failed", copy::LICENSES_UNAVAILABLE)
                    .description(reason.clone())
                    .retry_label(copy::TRY_AGAIN)
                    .on_retry(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                        this.model.retry_licenses(&this.on_action);
                        this.flush(cx);
                    })),
            );
        } else {
            section = section.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_5()
                    .child(Spinner::new("licenses-loading"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(copy::LOADING_LICENSES),
                    ),
            );
        }
        SettingsPageContainer::new("settings-licenses-page")
            .child(div().flex().child(back))
            .child(section)
    }

    fn page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsPageContainer {
        let message = match &self.model.access {
            AccessState::Ready if self.model.licences_view => return self.licenses(window, cx),
            AccessState::Ready => None,
            AccessState::Disconnected => Some(copy::CONNECT_DISCONNECTED.to_owned()),
            AccessState::Checking => Some(copy::CHECKING_ACCESS.to_owned()),
            AccessState::Denied(message) => Some(message.clone()),
        };
        let page = SettingsPageContainer::new("settings-about-page");
        if let Some(message) = message {
            return page.child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(message),
            );
        }
        let page = page.child(self.app(cx)).child(self.legal(cx));
        match self.danger(cx) {
            Some(danger) => page.child(danger),
            None => page,
        }
    }
}

impl Render for AboutScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.server.is_some() {
            self.theme = Theme::installed(cx).clone();
        }
        let page = self.page(window, cx);
        let dialog = self.uninstall_dialog(window, cx);
        div()
            .relative()
            .size_full()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(
                div()
                    .id("settings-about")
                    .size_full()
                    .overflow_y_scroll()
                    .child(page),
            )
            .children(dialog)
    }
}
