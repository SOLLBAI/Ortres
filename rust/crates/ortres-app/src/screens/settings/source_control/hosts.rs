//! What a host of repositories needs: its app's sign-in, tokens, accounts, or its own fields.

use gpui_kit::assets::IconName;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::rules::{self, AppSignIn, Credentials, Field, HostLogins, Setup, is_stored};
use super::{SourceControlScreen, code, controls, copy, link, login, small};
use crate::live;
use crate::screens::settings::connected::{
    Notice, TextField, flag, row_input, text, update_settings,
};
use crate::screens::settings::fields::{Place, Stored};
use crate::screens::thread::timeline::clock::Clock;
use crate::theme::Theme;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Choice, IconButton, InputField, InputSize, SettingsRow,
    Switch,
};

/// A sign-in through the host's app, approved on the host with a code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignIn {
    Starting,
    Waiting {
        code: String,
        url: String,
        expires: i64,
    },
    Failed(String),
}

fn note(text: impl Into<SharedString>, theme: &Theme) -> Div {
    small(theme).max_w(px(672.)).child(text.into())
}

fn warning(text: String, theme: &Theme) -> Div {
    div().text_xs().text_color(theme.colors.warning).child(text)
}

fn line() -> Div {
    div().flex().items_center().justify_between().gap_3()
}

impl SourceControlScreen {
    /// Changes the stored settings of one host, then asks the server what it finds now.
    fn save_host(&mut self, kind: &str, label: &str, fields: Value, cx: &mut Context<Self>) {
        self.saving.insert(kind.to_owned());
        let (kind, label) = (kind.to_owned(), label.to_owned());
        let patch = json!({ "sourceControlHosts": { &kind: fields } });
        update_settings(cx, patch, move |this: &mut Self, result, cx| {
            this.saving.remove(&kind);
            match result {
                Ok(_) => {
                    this.form.forget(&format!("token:{kind}"));
                    this.scan(cx);
                }
                Err(error) => {
                    this.notice = Some(Notice::error(copy::not_saved(&label), error));
                }
            }
            this.form.forget(&format!("field:{kind}"));
            cx.notify();
        });
        cx.notify();
    }

    pub(super) fn host_details(
        &mut self,
        setup: Setup,
        item: &Value,
        stored: &Stored,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let kind = text(item, "kind").unwrap_or_default();
        let is_locked = stored.is_locked(Place::Server) || self.saving.contains(kind);
        let saved = self.settings(cx)["sourceControlHosts"][kind].clone();
        let credentials = match setup {
            Setup::Fields(fields) => {
                return self.host_fields(fields, item, &saved, is_locked, window, cx);
            }
            Setup::Credentials(credentials) => credentials,
        };
        let app = credentials
            .app
            .as_ref()
            .filter(|_| flag(item, "appSignIn") == Some(true));
        let rule = || div().flex_1().h(px(1.)).bg(theme.colors.border);
        let or = app.map(|_| {
            small(theme)
                .flex()
                .items_center()
                .gap_3()
                .child(rule())
                .child(copy::OWN_CREDENTIALS)
                .child(rule())
        });
        let app = app.map(|app| self.app_card(app, item, &saved, is_locked, theme, cx));
        let token = self.token_form(credentials, item, &saved, is_locked, window, cx);
        let accounts = (text(item, "status") == Some("available"))
            .then(|| self.accounts(credentials, item, &saved, is_locked, cx));
        div()
            .flex()
            .flex_col()
            .gap_6()
            .children(app)
            .children(or)
            .child(token)
            .children(accounts)
    }

    fn host_fields(
        &mut self,
        fields: &'static [Field],
        item: &Value,
        saved: &Value,
        is_locked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let kind = text(item, "kind").unwrap_or_default().to_owned();
        let label = text(item, "label").unwrap_or_default().to_owned();
        let mut form = div().mx(px(-16.)).flex().flex_col();
        for field in fields {
            let value = &saved[field.key];
            let input = if field.is_secret {
                TextField::secret(if is_stored(value) {
                    copy::SAVED_SECRET
                } else {
                    ""
                })
            } else {
                TextField::new(value.as_str().unwrap_or_default().to_owned(), field.example)
            };
            let id = format!("field:{kind}:{}:{}", field.key, is_stored(value));
            let (host, name, key) = (kind.clone(), label.clone(), field.key);
            let state = self
                .form
                .text(id.clone(), input, window, cx, move |this, value, _, cx| {
                    this.save_host(&host, &name, json!({ key: value.trim() }), cx);
                });
            form = form.child(
                SettingsRow::new(id.clone(), field.title)
                    .description(field.about)
                    .control(row_input(id, state, field.title, is_locked)),
            );
        }
        let cleared: Map<String, Value> = saved
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, _)| (key.clone(), json!("")))
            .collect();
        let has_saved = saved
            .as_object()
            .is_some_and(|saved| saved.values().any(is_stored));
        let remove = has_saved.then(|| {
            Button::new(format!("clear-{kind}"))
                .label(copy::REMOVE)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .disabled(is_locked)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.save_host(&kind, &label, Value::Object(cleared.clone()), cx);
                }))
        });
        div()
            .child(form)
            .children(remove.map(|remove| div().flex().justify_end().pt_2().child(remove)))
    }

    fn save_token(&mut self, kind: &str, label: &str, secret_key: &str, cx: &mut Context<Self>) {
        let host = self.token_host(kind, cx);
        let secret = self.form.value(secret_key, cx).trim().to_owned();
        if host.is_empty() || secret.is_empty() {
            return;
        }
        let saved = &self.settings(cx)["sourceControlHosts"][kind];
        let tokens = rules::with_entry(&saved["tokens"], &host, json!(secret));
        self.save_host(kind, label, json!({ "tokens": tokens }), cx);
    }

    fn token_host(&self, kind: &str, cx: &App) -> String {
        self.form
            .value(&format!("host:{kind}"), cx)
            .trim()
            .to_lowercase()
    }

    fn token_form(
        &mut self,
        credentials: &'static Credentials,
        item: &Value,
        saved: &Value,
        is_locked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let kind = text(item, "kind").unwrap_or_default().to_owned();
        let label = text(item, "label").unwrap_or_default().to_owned();
        let tokens = saved["tokens"].clone();
        let host_key = format!("host:{kind}");
        let field = TextField::new(credentials.public_host, credentials.public_host);
        let host_state = self
            .form
            .draft(host_key.clone(), field, window, cx, |_, _, _| {});
        let host = self.token_host(&kind, cx);
        let is_saved = is_stored(&tokens[&host]);
        let token_key = format!("token:{kind}:{host}:{is_saved}");
        let field = TextField::secret(if is_saved { copy::SAVED_SECRET } else { "" });
        let (sent_kind, sent_label, sent_key) = (kind.clone(), label.clone(), token_key.clone());
        let submit = move |this: &mut Self, cx: &mut Context<Self>| {
            this.save_token(&sent_kind, &sent_label, &sent_key, cx);
        };
        let on_enter = submit.clone();
        let token_state =
            self.form
                .draft(token_key.clone(), field, window, cx, move |this, _, cx| {
                    on_enter(this, cx);
                });
        let is_empty = self.form.value(&token_key, cx).trim().is_empty();
        let saved_hosts: Vec<&str> = tokens
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, token)| is_stored(token))
            .map(|(host, _)| host.as_str())
            .collect();
        let status = if saved_hosts.is_empty() {
            format!(
                "No token saved; the server uses {} or the {} login.",
                credentials.token_variable, credentials.cli
            )
        } else {
            format!("Saved for {}.", saved_hosts.join(", "))
        };
        let about = format!(
            "A token saved here is used before {} and the {} login, so {label} works without the {}. Give it {}.",
            credentials.token_variable,
            credentials.cli,
            credentials.cli_label,
            credentials.token_access
        );
        let site = if host.is_empty() {
            credentials.public_host
        } else {
            &host
        };
        let create = format!("https://{site}{}", credentials.token_path);
        let titled = |title: &'static str, input: InputField| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                .child(input)
        };
        let removed = rules::with_entry(&tokens, &host, json!(""));
        let (gone_kind, gone_label) = (kind.clone(), label.clone());
        let remove = is_saved.then(|| {
            Button::new(format!("remove-token-{kind}"))
                .label(copy::REMOVE)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .disabled(is_locked)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.save_host(&gone_kind, &gone_label, json!({ "tokens": removed }), cx);
                }))
        });
        let save = Button::new(format!("save-token-{kind}"))
            .label(copy::SAVE)
            .size(ButtonSize::Xs)
            .disabled(is_locked || host.is_empty() || is_empty)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| submit(this, cx)));
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .child(note(about, &theme))
                    .child(link(
                        format!("create-token-{kind}"),
                        copy::CREATE_TOKEN,
                        create,
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        titled(
                            copy::HOST,
                            InputField::new(host_key, host_state)
                                .size(InputSize::Sm)
                                .disabled(is_locked)
                                .aria_label(copy::HOST),
                        )
                        .w(px(192.))
                        .flex_none(),
                    )
                    .child(
                        titled(
                            copy::TOKEN,
                            InputField::new(token_key, token_state)
                                .size(InputSize::Sm)
                                .disabled(is_locked)
                                .aria_label(format!("{label} token")),
                        )
                        .flex_1()
                        .min_w_0(),
                    ),
            )
            .child(
                line()
                    .child(note(status, &theme).min_w_0())
                    .child(controls().children(remove).child(save)),
            )
    }

    fn accounts(
        &self,
        credentials: &'static Credentials,
        item: &Value,
        saved: &Value,
        is_locked: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let kind = text(item, "kind").unwrap_or_default().to_owned();
        let label = text(item, "label").unwrap_or_default();
        let groups = rules::host_logins(&item["auth"]);
        if groups.is_empty() {
            return note(
                format!(
                    "Sign in with {} on the server host, then rescan to choose accounts here.",
                    credentials.login
                ),
                &theme,
            );
        }
        let key = format!("accounts:{kind}");
        let is_open = self.revealed.contains(&key);
        let (icon, action) = if is_open {
            (IconName::EyeOff, format!("Hide {label} accounts"))
        } else {
            (IconName::Eye, format!("Reveal {label} accounts"))
        };
        let reveal = IconButton::new(format!("reveal-{kind}"), icon)
            .label(action)
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.flip_reveal(&key);
                cx.notify();
            }));
        let about = format!(
            "Choose which {} login each {label} host uses, or turn a host off.",
            credentials.cli
        );
        let mut accounts = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(line().child(note(about, &theme).min_w_0()).child(reveal));
        for group in &groups {
            accounts = accounts.child(self.host_account(
                credentials.cli,
                (&kind, label),
                group,
                &saved["hosts"],
                (is_locked, is_open),
                cx,
            ));
        }
        accounts
    }

    fn host_account(
        &self,
        cli: &'static str,
        (kind, label): (&str, &str),
        group: &HostLogins,
        hosts: &Value,
        (is_locked, is_open): (bool, bool),
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let host = group.host.clone();
        let choice = &hosts[&host];
        let is_enabled = flag(choice, "enabled") != Some(false);
        let pinned = text(choice, "account");
        let is_stale = pinned.is_some_and(|pin| !group.usable.iter().any(|it| it == pin));
        // Each change sends the whole map of hosts with this one changed.
        let screen = cx.weak_entity();
        let change = {
            let (hosts, host) = (hosts.clone(), host.clone());
            let (kind, label) = (kind.to_owned(), label.to_owned());
            move |enabled: Option<bool>, account: Option<Option<&str>>, cx: &mut App| {
                let fields = json!({ "hosts": rules::next_hosts(&hosts, &host, enabled, account) });
                let _ = screen.update(cx, |this, cx| this.save_host(&kind, &label, fields, cx));
            }
        };
        let enable = change.clone();
        let only = match group.usable.as_slice() {
            [only] => Some(
                small(&theme)
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(copy::SIGNED_IN_AS)
                    .child(code(&login(only, is_open), &theme)),
            ),
            _ => None,
        };
        let head = line()
            .child(
                div()
                    .min_w_0()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(host.clone()),
                    )
                    .children(only),
            )
            .child(
                Switch::new(format!("use-{kind}-{host}"))
                    .checked(is_enabled)
                    .disabled(is_locked)
                    .aria_label(format!("Use {label} on {host}"))
                    .on_change(move |checked, _, cx| enable(Some(*checked), None, cx)),
            );
        let pick = change.clone();
        let select = (group.usable.len() > 1).then(|| {
            let active = match &group.active {
                Some(account) => format!("Active {cli} account ({})", login(account, is_open)),
                None => format!("Active {cli} account"),
            };
            let value = pinned.filter(|_| !is_stale).unwrap_or_default().to_owned();
            let mut options = Choice::new(format!("account-{kind}-{host}"), value)
                .option("", active)
                .disabled(is_locked || !is_enabled)
                .aria_label(format!("{label} account for {host}"))
                .on_pick(move |value, _, cx| {
                    let account = Some(value.as_ref()).filter(|value| !value.is_empty());
                    pick(None, Some(account), cx);
                });
            for (index, account) in group.usable.iter().enumerate() {
                let shown = if is_open {
                    account.clone()
                } else {
                    format!("Account {}", index + 1)
                };
                options = options.option(account.clone(), shown);
            }
            line()
                .child(small(&theme).child(copy::ACCOUNT))
                .child(options)
        });
        let stale = is_stale.then(|| {
            line()
                .child(warning(
                    format!(
                        "The chosen login is no longer signed in, so the active {cli} login is used."
                    ),
                    &theme,
                ))
                .child(
                    Button::new(format!("active-{kind}-{host}"))
                        .label(copy::USE_ACTIVE_LOGIN)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .disabled(is_locked)
                        .on_click(move |_, _, cx| change(None, Some(None), cx)),
                )
        });
        let broken = group.broken.iter().map(|(account, error)| {
            let shown = login(account, is_open);
            let text = match error {
                Some(error) => format!("{shown} can't be used: {error}"),
                None => format!("{shown} can't be used: {cli} reports this login as invalid."),
            };
            small(&theme).child(text)
        });
        let overridden = group.variable.as_ref().map(|variable| {
            warning(
                format!(
                    "{variable} is set on the server, so it overrides the account chosen here until it is unset."
                ),
                &theme,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(head)
            .children(select)
            .children(stale)
            .children(broken)
            .children(overridden)
    }

    fn sign_in(&mut self, kind: String, host: &'static str, cx: &mut Context<Self>) {
        self.sign_ins.insert(kind.clone(), SignIn::Starting);
        let input = json!({ "provider": kind, "host": host });
        live::call(
            cx,
            "sourceControl.signInStart",
            input.clone(),
            move |this: &mut Self, result, cx| {
                if this.sign_ins.get(&kind) != Some(&SignIn::Starting) {
                    return;
                }
                let prompt = match result {
                    Ok(prompt) => prompt,
                    Err(error) => {
                        this.sign_ins
                            .insert(kind, SignIn::Failed(error.to_string()));
                        cx.notify();
                        return;
                    }
                };
                let word = |key| text(&prompt, key).unwrap_or_default().to_owned();
                let waiting = SignIn::Waiting {
                    code: word("userCode"),
                    url: word("verificationUri"),
                    expires: prompt["expiresAt"].as_f64().unwrap_or_default() as i64,
                };
                this.sign_ins.insert(kind.clone(), waiting.clone());
                cx.notify();
                live::call(
                    cx,
                    "sourceControl.signInWait",
                    input,
                    move |this: &mut Self, result, cx| {
                        // A newer attempt or a cancel owns the state by now.
                        if this.sign_ins.get(&kind) == Some(&waiting) {
                            if let Err(error) = &result {
                                this.sign_ins
                                    .insert(kind, SignIn::Failed(error.to_string()));
                            } else {
                                this.sign_ins.remove(&kind);
                            }
                        }
                        if result.is_ok() {
                            this.scan(cx);
                        }
                        cx.notify();
                    },
                );
            },
        );
        cx.notify();
    }

    fn cancel_sign_in(&mut self, kind: &str, host: &'static str, cx: &mut Context<Self>) {
        self.sign_ins.remove(kind);
        let input = json!({ "provider": kind, "host": host });
        live::call(
            cx,
            "sourceControl.signInCancel",
            input,
            |_: &mut Self, _, _| {},
        );
        cx.notify();
    }

    fn app_card(
        &self,
        app: &'static AppSignIn,
        item: &Value,
        saved: &Value,
        is_locked: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let kind = text(item, "kind").unwrap_or_default().to_owned();
        let is_signed_in = is_stored(&saved["signIns"][app.host]);
        let state = self.sign_ins.get(&kind).filter(|_| !is_signed_in).cloned();
        let button = Button::new(format!("sign-in-{kind}"))
            .size(ButtonSize::Xs)
            .disabled(is_locked);
        let subtitle = div()
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .text_color(theme.colors.muted_foreground);
        let key = kind.clone();
        let (subtitle, action) = if is_signed_in {
            let signed_out = rules::with_entry(&saved["signIns"], app.host, json!(""));
            let name = text(item, "label").unwrap_or_default().to_owned();
            let account = rules::some(&item["auth"], "account");
            let subtitle = if is_stored(&saved["tokens"][app.host]) {
                subtitle.child(copy::TOKEN_OVERRIDES)
            } else if let Some(account) = account {
                subtitle.child(copy::SIGNED_IN_AS).child(self.account(
                    format!("app:{kind}"),
                    account,
                    cx,
                ))
            } else {
                subtitle.child(copy::SIGNED_IN)
            };
            let action = button
                .label(copy::SIGN_OUT)
                .variant(ButtonVariant::Outline)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.save_host(&key, &name, json!({ "signIns": signed_out }), cx);
                }));
            (subtitle, action)
        } else if matches!(state, Some(SignIn::Waiting { .. })) {
            let action = button
                .label(copy::CANCEL)
                .variant(ButtonVariant::Ghost)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.cancel_sign_in(&key, app.host, cx);
                }));
            (subtitle.child(copy::APPROVE_APP), action)
        } else {
            let label = if matches!(state, Some(SignIn::Failed(_))) {
                copy::TRY_AGAIN
            } else {
                copy::SIGN_IN
            };
            let action = button
                .label(label)
                .loading(state == Some(SignIn::Starting))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.sign_in(key.clone(), app.host, cx);
                }));
            (subtitle.child(copy::HIGHER_LIMIT), action)
        };
        let part = || div().border_t_1().border_color(theme.colors.border).px_3();
        let failed = match &state {
            Some(SignIn::Failed(message)) => Some(message.clone()),
            _ => None,
        };
        let border = if failed.is_some() {
            theme.colors.destructive.opacity(0.4)
        } else {
            theme.colors.border
        };
        let links = is_signed_in.then(|| {
            part()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_3()
                .py_2()
                .bg(theme.colors.muted.opacity(0.4))
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .child(div().flex_1().min_w(px(200.)).child(copy::APP_REACH))
                .child(link(
                    format!("install-{kind}"),
                    copy::INSTALL_APP,
                    app.install_url.to_owned(),
                ))
                .child(link(
                    format!("manage-{kind}"),
                    copy::MANAGE_APP,
                    app.revoke_url.to_owned(),
                ))
        });
        let prompt = match state {
            Some(SignIn::Waiting { code, url, expires }) => Some(
                part()
                    .py_4()
                    .bg(theme.colors.muted.opacity(0.4))
                    .child(device_code(code, url, expires, theme)),
            ),
            _ => None,
        };
        div()
            .rounded(px(12.))
            .border_1()
            .border_color(border)
            .bg(theme.colors.card)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .p_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(app.name),
                            )
                            .child(subtitle),
                    )
                    .child(action),
            )
            .children(prompt)
            .children(links)
            .children(failed.map(|message| {
                part()
                    .py_2()
                    .bg(theme.colors.destructive.opacity(0.05))
                    .text_xs()
                    .text_color(theme.colors.destructive)
                    .child(message)
            }))
    }
}

/// The code to approve on the host, one box for each character as the host prints it.
fn device_code(code: String, url: String, expires: i64, theme: &Theme) -> Div {
    let cells = code.chars().map(|letter| {
        if letter == '-' {
            return div().text_color(theme.colors.muted_foreground).child("–");
        }
        div()
            .h_10()
            .w_8()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.background)
            .child(letter.to_string())
    });
    let cells: Vec<Div> = cells.collect();
    let copied = code.clone();
    let time = Clock::new("locale").day_aware(expires, expires);
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .text_lg()
                .font_weight(FontWeight::MEDIUM)
                .font_family(theme.typography.code_font_family.clone())
                .children(cells)
                .child(
                    IconButton::new("copy-sign-in-code", IconName::Copy)
                        .label(copy::COPY_CODE)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconXs)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                        }),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_end()
                .gap_2()
                .child(
                    Button::new("open-sign-in-page")
                        .label(copy::COPY_AND_OPEN)
                        .icon(IconName::ExternalLink)
                        .size(ButtonSize::Sm)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                            if url.starts_with("https://") {
                                cx.open_url(&url);
                            }
                        }),
                )
                .child(small(theme).child(copy::expires(&time))),
        )
}
