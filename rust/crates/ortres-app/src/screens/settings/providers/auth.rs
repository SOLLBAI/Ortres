//! Signing in to a provider: `ProviderAuthenticationSection.tsx`. The account on the server is
//! what `provider.auth.subscribe` says; nothing typed here is kept after it was sent.

use std::collections::VecDeque;

use gpui_kit::component::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::rules::{self, Row};
use super::strings as copy;
use super::{ProvidersScreen, Question};
use crate::data::{DataError, StreamWatch};
use crate::live;
use crate::screens::settings::connected::{TextField, flag, list, row_input, text};
use crate::screens::thread::terminal::{TerminalView, Typed};
use crate::ui::button::{Button, ButtonSize, ButtonVariant, IconButton};
use crate::ui::select::{Select, SelectOption, SelectSize};
use crate::ui::settings::SettingsRow;

pub struct AuthPanel {
    instance: String,
    watch: Option<StreamWatch>,
    state: Option<Value>,
    /// The stream itself failed.
    broken: Option<SharedString>,
    error: Option<SharedString>,
    pending: bool,
    method: String,
    terminal: Option<SignInTerminal>,
}

/// The terminal of a sign-in that asks its questions there.
struct SignInTerminal {
    interaction: String,
    view: Entity<TerminalView>,
    _typed: Subscription,
    /// Answers wait here, so that they arrive in the order typed.
    queue: VecDeque<Value>,
    sending: bool,
}

impl AuthPanel {
    pub(super) fn state(&self) -> Option<&Value> {
        self.state.as_ref()
    }

    pub(super) fn instance(&self) -> &str {
        &self.instance
    }

    /// Takes in what the stream sent last; whether that is new.
    pub fn changed(&mut self) -> bool {
        let Some(watch) = &self.watch else {
            return false;
        };
        let latest = watch.latest();
        let broken = watch.error().map(SharedString::from);
        let changed = (latest.is_some() && latest != self.state) || broken != self.broken;
        if latest.is_some() {
            self.state = latest;
        }
        self.broken = broken;
        changed
    }
}

pub fn is_web_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// Whether the account row of an instance is shown.
fn has_account(provider: &Value) -> bool {
    let can = provider
        .get("setup")
        .and_then(|setup| flag(setup, "canAuthenticate"))
        == Some(true);
    can || (text(provider, "driver") == Some("acpRegistry")
        && flag(provider, "installed") == Some(true))
}

/// The state of a sign-in as the row draws it.
#[derive(Debug, PartialEq)]
pub struct AuthView {
    pub active: bool,
    pub signed_in: bool,
    pub needs_docs: bool,
    pub discovering: bool,
    pub uses_credentials: bool,
    pub description: String,
    pub failure: Option<String>,
}

pub fn auth_view(provider: &Value, state: Option<&Value>, broken: bool, place: &str) -> AuthView {
    let none = Value::Null;
    let state_value = state.unwrap_or(&none);
    let phase = text(state_value, "phase").unwrap_or("idle");
    let registry = text(provider, "driver") == Some("acpRegistry");
    let auth = provider.get("auth").unwrap_or(&none);
    let interaction = state_value
        .get("interaction")
        .and_then(|interaction| text(interaction, "type"));
    let active = matches!(phase, "starting" | "waiting" | "verifying");
    let signed_in = match text(auth, "status") {
        Some("authenticated") => true,
        Some("unknown") => phase == "succeeded",
        _ => false,
    };
    let discovering =
        registry && !active && !signed_in && !broken && state_value.get("methods").is_none();
    let can_authenticate = provider
        .get("setup")
        .and_then(|setup| flag(setup, "canAuthenticate"));
    let no_methods = state_value
        .get("methods")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty);
    let needs_docs =
        !active && !signed_in && (can_authenticate == Some(false) || (registry && no_methods));
    let uses_credentials = text(provider, "driver") == Some("antigravity")
        && matches!(
            text(auth, "type"),
            Some("gemini-api-key" | "agent-platform")
        );
    let description = match phase {
        "starting" => text(state_value, "message")
            .unwrap_or(if uses_credentials {
                copy::CONNECTING
            } else {
                copy::STARTING_SIGN_IN
            })
            .to_owned(),
        "verifying" if uses_credentials => copy::CHECKING_CREDENTIALS.to_owned(),
        "verifying" => copy::CHECKING_ACCOUNT.to_owned(),
        "waiting" => match interaction {
            Some("terminal") => copy::FINISH_IN_TERMINAL,
            Some("credentials") => copy::ENTER_CREDENTIALS,
            _ => copy::FINISH_IN_BROWSER,
        }
        .to_owned(),
        _ if signed_in => copy::SIGNED_IN.to_owned(),
        _ if discovering => copy::DISCOVERING.to_owned(),
        _ if needs_docs => copy::EXTERNAL_SETUP.to_owned(),
        _ if uses_credentials => format!("Connect on {place} to load models."),
        _ => format!("Sign in on {place}."),
    };
    AuthView {
        active,
        signed_in,
        needs_docs,
        discovering,
        uses_credentials,
        description,
        failure: text(state_value, "message")
            .filter(|_| phase == "failed")
            .map(str::to_owned),
    }
}

impl ProvidersScreen {
    /// Follows the sign-in of the open instance, and of no other.
    pub(super) fn follow_auth(&mut self, cx: &mut Context<Self>) {
        let wanted = self
            .selected_row()
            .map(|row| row.id)
            .filter(|_| self.can_manage)
            .filter(|id| rules::live_provider(self.config(), id).is_some_and(has_account));
        if self.auth.as_ref().map(|auth| &auth.instance) == wanted.as_ref() {
            return;
        }
        self.auth = wanted.clone().map(|instance| AuthPanel {
            instance,
            watch: None,
            state: None,
            broken: None,
            error: None,
            pending: false,
            method: String::new(),
            terminal: None,
        });
        let Some(id) = wanted else {
            return;
        };
        let input = json!({ "instanceId": id });
        live::run(
            cx,
            move |data| async move { data.watch(None, "provider.auth.subscribe", input).await },
            move |this, watch, cx| {
                let Some(auth) = this.auth.as_mut().filter(|auth| auth.instance == id) else {
                    return;
                };
                match watch {
                    Ok(watch) => {
                        auth.watch = Some(watch);
                        auth.changed();
                    }
                    Err(error) => auth.broken = Some(error.to_string().into()),
                }
                cx.notify();
            },
        );
    }

    fn auth_call(
        &mut self,
        method: &'static str,
        mut input: Map<String, Value>,
        done: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(auth) = self.auth.as_mut().filter(|auth| !auth.pending) else {
            return;
        };
        auth.pending = true;
        auth.error = None;
        let id = auth.instance.clone();
        input.insert("instanceId".to_owned(), json!(id));
        live::call(
            cx,
            method,
            Value::Object(input),
            move |this, result: Result<Value, DataError>, cx| {
                if let Some(auth) = this.auth.as_mut().filter(|auth| auth.instance == id) {
                    auth.pending = false;
                    match result {
                        Ok(_) => done(this, cx),
                        Err(error) => auth.error = Some(error.to_string().into()),
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    /// The terminal of the open interaction, with all output so far.
    fn sign_in_terminal(
        &mut self,
        interaction: &Value,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TerminalView>> {
        let id = text(interaction, "id")?.to_owned();
        let output = text(interaction, "output").unwrap_or_default();
        let offset = interaction
            .get("outputOffset")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| output.encode_utf16().count() as u64);
        let auth = self.auth.as_mut()?;
        if auth.terminal.as_ref().is_none_or(|it| it.interaction != id) {
            let view = cx.new(TerminalView::relayed);
            let typed = cx.subscribe(&view, |this, _, typed: &Typed, cx| {
                let response = match typed {
                    Typed::Data(data) => json!({ "type": "terminal", "data": data }),
                    Typed::Size { rows, cols } => json!({
                        "type": "terminal",
                        "data": "",
                        "size": { "cols": cols, "rows": rows },
                    }),
                };
                this.answer_terminal(response, cx);
            });
            auth.terminal = Some(SignInTerminal {
                interaction: id,
                view,
                _typed: typed,
                queue: VecDeque::new(),
                sending: false,
            });
        }
        let view = auth.terminal.as_ref()?.view.clone();
        view.update(cx, |view, cx| view.show_output(output, offset, cx));
        Some(view)
    }

    fn answer_terminal(&mut self, response: Value, cx: &mut Context<Self>) {
        if let Some(terminal) = self.auth.as_mut().and_then(|it| it.terminal.as_mut()) {
            terminal.queue.push_back(response);
        }
        self.send_terminal(cx);
    }

    fn send_terminal(&mut self, cx: &mut Context<Self>) {
        let flow = self.flow_input();
        let Some(auth) = self.auth.as_mut() else {
            return;
        };
        let instance = auth.instance.clone();
        let Some(terminal) = auth.terminal.as_mut().filter(|it| !it.sending) else {
            return;
        };
        let Some(response) = terminal.queue.pop_front() else {
            return;
        };
        terminal.sending = true;
        let mut input = flow;
        input.insert("instanceId".to_owned(), json!(instance));
        input.insert("interactionId".to_owned(), json!(terminal.interaction));
        input.insert("response".to_owned(), response);
        live::call(
            cx,
            "provider.auth.respond",
            Value::Object(input),
            move |this, result: Result<Value, DataError>, cx| {
                let Some(auth) = this.auth.as_mut().filter(|it| it.instance == instance) else {
                    return;
                };
                if let Some(terminal) = auth.terminal.as_mut() {
                    terminal.sending = false;
                    if result.is_err() {
                        terminal.queue.clear();
                    }
                }
                if let Err(error) = result {
                    auth.error = Some(error.to_string().into());
                    cx.notify();
                }
                this.send_terminal(cx);
            },
        );
    }

    fn auth_state(&self, key: &str) -> Option<&Value> {
        self.auth.as_ref()?.state.as_ref()?.get(key)
    }

    fn flow_input(&self) -> Map<String, Value> {
        let mut input = Map::new();
        if let Some(flow) = self.auth_state("flowId").filter(|flow| flow.is_string()) {
            input.insert("flowId".to_owned(), flow.clone());
        }
        input
    }

    fn respond(
        &mut self,
        response: Value,
        done: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let interaction = self
            .auth_state("interaction")
            .and_then(|interaction| interaction.get("id"))
            .cloned();
        let mut input = self.flow_input();
        if let Some(interaction) = interaction {
            input.insert("interactionId".to_owned(), interaction);
            input.insert("response".to_owned(), response);
            self.auth_call("provider.auth.respond", input, done, cx);
        }
    }

    /// The server is told of the consent before the page may be used.
    pub(super) fn use_link(&mut self, url: String, copies: bool, cx: &mut Context<Self>) {
        if !is_web_url(&url) {
            if let Some(auth) = &mut self.auth {
                auth.error = Some(copy::NOT_A_WEB_ADDRESS.into());
            }
            return cx.notify();
        }
        let consents = self
            .auth_state("interaction")
            .filter(|interaction| text(interaction, "type") == Some("browser"))
            .and_then(|interaction| flag(interaction, "requiresConsent"))
            == Some(true);
        let hand_over = move |_: &mut Self, cx: &mut Context<Self>| {
            if copies {
                cx.write_to_clipboard(ClipboardItem::new_string(url));
            } else {
                cx.open_url(&url);
            }
        };
        if consents {
            self.respond(
                json!({ "type": "browser", "action": "accept" }),
                hand_over,
                cx,
            );
        } else {
            hand_over(self, cx);
        }
    }

    fn send_credentials(&mut self, cx: &mut Context<Self>) {
        let names: Vec<String> = self
            .auth_state("interaction")
            .map_or(&[][..], |interaction| list(interaction, "fields"))
            .iter()
            .filter_map(|field| text(field, "name").map(str::to_owned))
            .collect();
        let values: Map<String, Value> = names
            .into_iter()
            .map(|name| {
                let value = self.form.value(&format!("auth-field-{name}"), cx);
                (name, json!(value))
            })
            .collect();
        self.respond(
            json!({ "type": "credentials", "values": values }),
            |this, _| this.form.forget("auth-"),
            cx,
        );
    }

    pub(super) fn send_callback(&mut self, cx: &mut Context<Self>) {
        let url = self.form.value("auth-callback", cx).trim().to_owned();
        if url.is_empty() {
            return;
        }
        let mut input = self.flow_input();
        input.insert("callbackUrl".to_owned(), json!(url));
        self.auth_call(
            "provider.auth.complete",
            input,
            |this, _| this.form.forget("auth-"),
            cx,
        );
    }

    pub(super) fn sign_out(&mut self, id: String, cx: &mut Context<Self>) {
        if self.auth.as_ref().is_some_and(|auth| auth.instance == id) {
            self.auth_call("provider.auth.logout", Map::new(), |_, _| {}, cx);
        }
    }

    pub(super) fn auth_row(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let provider = rules::live_provider(self.config(), &row.id)?.clone();
        let auth = self.auth.as_ref().filter(|auth| auth.instance == row.id)?;
        let place = self.environment_label();
        let view = auth_view(
            &provider,
            auth.state.as_ref(),
            auth.broken.is_some(),
            &place,
        );
        let blocked = auth.pending || auth.broken.is_some() || view.discovering;
        let known = auth.state.is_some();
        let error = auth.error.clone().or_else(|| auth.broken.clone());
        let method = auth.method.clone();
        let interaction = self.auth_state("interaction").cloned().unwrap_or_default();
        let kind = text(&interaction, "type").unwrap_or_default().to_owned();
        let url = match kind.as_str() {
            "browser" | "deviceCode" => text(&interaction, "url"),
            _ => self
                .auth
                .as_ref()
                .and_then(|auth| auth.state.as_ref())
                .and_then(|state| text(state, "authorizationUrl")),
        }
        .map(str::to_owned);
        let methods: Vec<(String, String)> = self
            .auth
            .as_ref()
            .and_then(|auth| auth.state.as_ref())
            .map_or(&[][..], |state| list(state, "methods"))
            .iter()
            .filter_map(|method| {
                let id = text(method, "id")?;
                Some((id.to_owned(), text(method, "name").unwrap_or(id).to_owned()))
            })
            .collect();
        let has_flow = self.flow_input().contains_key("flowId");
        let setup = provider.get("setup").unwrap_or(&Value::Null);
        let button = |id: &'static str, label: &'static str| {
            Button::new(id)
                .label(label)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Sm)
        };
        let mut control = div()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_2();
        if !view.active && methods.len() > 1 {
            let mut options = vec![SelectOption::new("", copy::PROVIDER_DEFAULT)];
            options.extend(
                methods
                    .iter()
                    .map(|(id, name)| SelectOption::new(id.clone(), name.clone())),
            );
            let state = self.form.select(
                "auth-method",
                options,
                &method,
                window,
                cx,
                |this, method, _, cx| {
                    if let Some(auth) = &mut this.auth {
                        auth.method = method;
                    }
                    cx.notify();
                },
            );
            control = control.child(
                div().w(px(180.)).child(
                    Select::new("auth-method", state)
                        .size(SelectSize::Sm)
                        .disabled(blocked)
                        .aria_label(copy::SIGN_IN_METHOD),
                ),
            );
        }
        if let Some(url) = &url {
            let (open, copied) = (url.clone(), url.clone());
            control = control
                .child(
                    button("auth-open", copy::OPEN_BROWSER)
                        .disabled(blocked)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.use_link(open.clone(), false, cx);
                        })),
                )
                .child(
                    IconButton::new("auth-copy", IconName::Copy)
                        .label(copy::COPY_SIGN_IN_LINK)
                        .tooltip(copy::COPY_SIGN_IN_LINK)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconSm)
                        .disabled(blocked)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.use_link(copied.clone(), true, cx);
                        })),
                );
        }
        let docs = text(setup, "documentationUrl")
            .filter(|url| view.needs_docs && is_web_url(url))
            .map(str::to_owned);
        if let Some(docs) = docs {
            control =
                control.child(button("auth-docs", copy::OPEN_DOCS).on_click(
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| cx.open_url(&docs),
                ));
        } else if view.active && has_flow {
            control = control.child(
                button("auth-cancel", copy::CANCEL)
                    .aria_label(copy::CANCEL_SIGN_IN)
                    .variant(ButtonVariant::Ghost)
                    .disabled(blocked)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let input = this.flow_input();
                        this.auth_call("provider.auth.cancel", input, |_, _| {}, cx);
                    })),
            );
        } else if !view.active && !view.needs_docs && flag(setup, "canAuthenticate") != Some(false)
        {
            let retry = self
                .auth_state("phase")
                .and_then(Value::as_str)
                .is_some_and(|phase| matches!(phase, "failed" | "cancelled"));
            let label = match (view.signed_in, retry, view.uses_credentials) {
                (true, _, _) => copy::CHANGE_ACCOUNT,
                (_, true, true) => copy::RETRY_CONNECTION,
                (_, true, false) => copy::RETRY_SIGN_IN,
                (_, false, true) => copy::CONNECT,
                (_, false, false) => copy::SIGN_IN,
            };
            let usable = known && row.enabled() && flag(&provider, "installed") == Some(true);
            control = control.child(
                button("auth-start", label)
                    .disabled(blocked || !usable)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let mut input = Map::new();
                        if let Some(auth) = this.auth.as_ref().filter(|it| !it.method.is_empty()) {
                            input.insert("methodId".to_owned(), json!(auth.method));
                        }
                        this.auth_call("provider.auth.start", input, |_, _| {}, cx);
                    })),
            );
        }
        let can_log_out = provider
            .get("auth")
            .and_then(|auth| flag(auth, "canLogout"))
            .or_else(|| flag(setup, "canAuthenticate"))
            == Some(true);
        if !view.active && view.signed_in && can_log_out {
            let id = row.id.clone();
            control = control.child(
                button("auth-sign-out", copy::SIGN_OUT)
                    .variant(ButtonVariant::Ghost)
                    .disabled(blocked || !known)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.question = Some(Question::SignOut(id.clone()));
                        cx.notify();
                    })),
            );
        }
        let mut account = SettingsRow::new("instance-account", copy::ACCOUNT)
            .description(view.description)
            .control(control);
        if let Some(failure) = view.failure {
            account = account.status(failure);
        }
        let line = || div().px_4().pb_3().text_sm();
        let mut block = div().flex().flex_col().child(account);
        if kind == "deviceCode"
            && let Some(code) = text(&interaction, "userCode")
        {
            block = block.child(line().child(format!("Enter code {code} in your browser.")));
        }
        if kind == "terminal"
            && view.active
            && let Some(terminal) = self.sign_in_terminal(&interaction, cx)
        {
            block = block.child(
                line().child(
                    div()
                        .h_64()
                        .overflow_hidden()
                        .rounded_md()
                        .border_1()
                        .border_color(self.theme.colors.border)
                        .child(terminal),
                ),
            );
        }
        if kind == "credentials" {
            block = block.child(self.credential_fields(&interaction, blocked, window, cx));
        }
        let takes_callback = match kind.as_str() {
            "browser" => flag(&interaction, "acceptsCallback") == Some(true),
            other => other.is_empty(),
        };
        if url.is_some() && takes_callback {
            let state = self.form.draft(
                "auth-callback",
                TextField::secret(""),
                window,
                cx,
                |this, _, cx| this.send_callback(cx),
            );
            let empty = self.form.value("auth-callback", cx).trim().is_empty();
            block = block.child(
                line()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(copy::PASTE_CALLBACK)
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(row_input(
                                "auth-callback",
                                state,
                                copy::PASTE_CALLBACK,
                                blocked,
                            ))
                            .child(
                                button("auth-callback-send", copy::CONTINUE)
                                    .disabled(blocked || empty)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.send_callback(cx);
                                    })),
                            ),
                    ),
            );
        }
        Some(block.when_some(error, |block, error| {
            block.child(
                line()
                    .text_color(self.theme.colors.error_foreground)
                    .child(error),
            )
        }))
    }

    fn credential_fields(
        &mut self,
        interaction: &Value,
        blocked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut fields = div().flex().flex_col().gap_2().px_4().pb_3();
        for field in list(interaction, "fields") {
            let Some(name) = text(field, "name") else {
                continue;
            };
            let label = text(field, "label").unwrap_or(name).to_owned();
            let input = if flag(field, "secret") == Some(false) {
                TextField::new("", "")
            } else {
                TextField::secret("")
            };
            let state = self.form.draft(
                format!("auth-field-{name}"),
                input,
                window,
                cx,
                |this, _, cx| this.send_credentials(cx),
            );
            fields = fields
                .child(div().text_sm().child(label.clone()))
                .child(row_input(
                    format!("auth-field-{name}"),
                    state,
                    label,
                    blocked,
                ));
        }
        fields.child(
            div().flex().child(
                Button::new("auth-credentials-send")
                    .label(copy::CONNECT)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .disabled(blocked)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.send_credentials(cx);
                    })),
            ),
        )
    }
}
