//! Installing a provider's program from the app, and the sign-in of the Codex that Ortres
//! manages: `ProviderSetupSection.tsx`, `CodexSetupSection.tsx` and `ChatGptAccountPicker.tsx`.

use gpui_kit::assets::IconName;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::rules::{self, Row};
use super::strings as copy;
use super::{ProvidersScreen, Question};
use crate::data::{DataError, StreamWatch};
use crate::live::{self, Live};
use crate::screens::settings::connected::{TextField, flag, list, row_input, text};
use crate::ui::button::{Button, ButtonSize, ButtonVariant, IconButton};
use crate::ui::dialog::Dialog;
use crate::ui::settings::SettingsRow;

/// The account that is not saved yet.
const ANOTHER: &str = "chatgpt-change-account";

/// What the app does next, once the server got there.
#[derive(Debug)]
enum Step {
    /// Sign in once this installation left a runtime.
    SignIn { started: Value, method: String },
    /// Open the sign-in page of this flow once it waits for the browser.
    OpenPage { flow: String },
}

/// A sign-in that runs on this computer for a server somewhere else.
struct Handoff {
    watch: Option<StreamWatch>,
    state: Option<Value>,
    opened: bool,
    imported: bool,
}

pub struct SetupPanel {
    instance: String,
    watch: Option<StreamWatch>,
    install: Option<Value>,
    /// The stream itself failed.
    broken: Option<SharedString>,
    error: Option<SharedString>,
    pending: bool,
    step: Option<Step>,
    handoff: Option<Handoff>,
    /// A sign-in this screen started; the server is asked to look again once it succeeded.
    awaiting: bool,
    /// The account picker, with the chosen method.
    picker: Option<String>,
}

impl SetupPanel {
    /// Takes in what the streams sent last; whether that is new.
    pub fn changed(&mut self) -> bool {
        let mut changed = false;
        if let Some(watch) = &self.watch {
            let latest = watch.latest();
            let broken = watch.error().map(SharedString::from);
            changed = (latest.is_some() && latest != self.install) || broken != self.broken;
            if latest.is_some() {
                self.install = latest;
            }
            self.broken = broken;
        }
        if let Some(handoff) = &mut self.handoff
            && let Some(latest) = handoff.watch.as_ref().and_then(StreamWatch::latest)
            && handoff.state.as_ref() != Some(&latest)
        {
            handoff.state = Some(latest);
            changed = true;
        }
        changed
    }
}

/// `readCodexSetupMode`.
pub(super) fn is_managed_codex(row: &Row) -> bool {
    row.driver == "codex" && text(row.config(), "setupMode") == Some("managed")
}

fn is_running(phase: &str) -> bool {
    matches!(phase, "downloading" | "extracting" | "verifying")
}

fn phase(state: Option<&Value>) -> &str {
    state.and_then(|it| text(it, "phase")).unwrap_or("idle")
}

/// Whether the `started` installation left a usable runtime; `None` until settled.
pub(super) fn settled_install(started: &Value, current: Option<&Value>) -> Option<bool> {
    // The stream can still carry the operation before when start returns.
    let state = if is_running(phase(Some(started))) {
        current.filter(|it| it["operationId"] == started["operationId"])?
    } else {
        started
    };
    let now = phase(Some(state));
    (!is_running(now))
        .then(|| !matches!(now, "failed" | "cancelled") && state["installedVersion"].is_string())
}

/// The sign-in page of a flow: `Some(Some(url))` once it waits for the browser, `Some(None)`
/// once it ended without one.
pub(super) fn settled_page(state: Option<&Value>, flow: Option<&str>) -> Option<Option<String>> {
    let state = state?;
    let current = text(state, "flowId")?;
    if flow.is_some_and(|flow| flow != current) {
        return None;
    }
    match phase(Some(state)) {
        "succeeded" | "failed" | "cancelled" => Some(None),
        "waiting" => {
            let interaction = &state["interaction"];
            let url = if text(interaction, "type") == Some("browser") {
                text(interaction, "url")
            } else {
                text(state, "authorizationUrl")
            };
            url.map(|url| Some(url.to_owned()))
        }
        _ => None,
    }
}

fn megabytes(state: &Value, key: &str) -> Option<String> {
    let bytes = state[key].as_f64()?;
    Some(format!("{:.1}", bytes / 1_000_000.0))
}

/// The line about the runtime, for Antigravity or the managed Codex.
pub(super) fn runtime_line(
    state: Option<&Value>,
    codex: bool,
    installed: bool,
    custom: bool,
    enabled: bool,
) -> String {
    let Some(state) = state else {
        return if codex {
            "Ortres downloads and manages Codex for you.".to_owned()
        } else {
            "Checking the Antigravity runtime.".to_owned()
        };
    };
    match phase(Some(state)) {
        "downloading" => {
            let done = megabytes(state, "downloadedBytes").unwrap_or_default();
            match megabytes(state, "totalBytes") {
                Some(total) if codex => format!("Downloading {done} of {total} MB."),
                Some(total) => format!("Downloading {done} MB of {total} MB."),
                None => format!("Downloading {done} MB."),
            }
        }
        "extracting" if codex => "Installing Codex.".to_owned(),
        "extracting" => "Extracting Antigravity.".to_owned(),
        "verifying" if codex => "Checking Codex.".to_owned(),
        "verifying" => "Checking the downloaded runtime.".to_owned(),
        _ if codex && state["installedVersion"].is_string() => {
            let version = text(state, "installedVersion").unwrap_or_default();
            if text(state, "source") == Some("local") {
                format!("Using your installed Codex · v{version}.")
            } else {
                format!("Managed by Ortres · v{version}.")
            }
        }
        _ if codex => text(state, "message")
            .unwrap_or("Ortres downloads and manages Codex for you.")
            .to_owned(),
        _ if installed => "Installed.".to_owned(),
        _ if custom && enabled => "The configured Antigravity runtime is unavailable.".to_owned(),
        _ if custom => "The configured Antigravity runtime has not been checked.".to_owned(),
        _ => match state["totalBytes"].as_f64().filter(|it| *it > 0.0) {
            Some(total) => format!("{} MB download.", (total / 1_000_000.0).ceil()),
            None => "Not installed.".to_owned(),
        },
    }
}

impl ProvidersScreen {
    /// Follows the installation of the open instance, where it has one.
    pub(super) fn follow_setup(&mut self, cx: &mut Context<Self>) {
        let wanted = self
            .selected_row()
            .filter(|row| self.can_manage && (row.driver == "antigravity" || is_managed_codex(row)))
            .map(|row| row.id);
        if self.setup.as_ref().map(|it| &it.instance) == wanted.as_ref() {
            return;
        }
        self.setup = wanted.clone().map(|instance| SetupPanel {
            instance,
            watch: None,
            install: None,
            broken: None,
            error: None,
            pending: false,
            step: None,
            handoff: None,
            awaiting: false,
            picker: None,
        });
        let Some(id) = wanted else {
            return;
        };
        let input = json!({ "instanceId": id });
        live::run(
            cx,
            move |data| async move { data.watch(None, "provider.install.subscribe", input).await },
            move |this, watch, cx| {
                let Some(setup) = this.setup.as_mut().filter(|it| it.instance == id) else {
                    return;
                };
                match watch {
                    Ok(watch) => {
                        setup.watch = Some(watch);
                        setup.changed();
                    }
                    Err(error) => setup.broken = Some(error.to_string().into()),
                }
                cx.notify();
            },
        );
    }

    /// Takes the next step of a setup, after something arrived from the server.
    pub(super) fn advance_setup(&mut self, cx: &mut Context<Self>) {
        let auth = self.auth.as_ref().and_then(|it| it.state().cloned());
        let Some(setup) = self.setup.as_mut() else {
            return;
        };
        match &setup.step {
            Some(Step::SignIn { started, method }) => {
                if let Some(ready) = settled_install(started, setup.install.as_ref()) {
                    let method = method.clone();
                    setup.step = None;
                    if ready {
                        self.sign_in_codex(method, cx);
                    }
                }
            }
            Some(Step::OpenPage { flow }) => {
                if let Some(page) = settled_page(auth.as_ref(), Some(flow)) {
                    setup.step = None;
                    if let Some(url) = page {
                        self.use_link(url, false, cx);
                    }
                }
            }
            None => {}
        }
        if let Some(setup) = self.setup.as_mut()
            && setup.awaiting
        {
            match phase(auth.as_ref()) {
                "succeeded" => {
                    setup.awaiting = false;
                    self.look_again(cx);
                }
                "failed" | "cancelled" => setup.awaiting = false,
                _ => {}
            }
        }
        self.advance_handoff(cx);
    }

    fn look_again(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.setup.as_ref().map(|it| it.instance.clone()) {
            let input = json!({ "instanceId": id });
            live::call(
                cx,
                "server.refreshProviders",
                input,
                |_: &mut Self, _, _| {},
            );
        }
    }

    fn setup_call(
        &mut self,
        method: &'static str,
        environment: Option<String>,
        mut input: Map<String, Value>,
        done: impl FnOnce(&mut Self, Value, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(setup) = self.setup.as_mut().filter(|it| !it.pending) else {
            return;
        };
        setup.pending = true;
        setup.error = None;
        let id = setup.instance.clone();
        input.insert("instanceId".to_owned(), json!(id));
        live::call_in(
            cx,
            environment,
            method,
            Value::Object(input),
            move |this, result: Result<Value, DataError>, cx| {
                if let Some(setup) = this.setup.as_mut().filter(|it| it.instance == id) {
                    setup.pending = false;
                    match result {
                        Ok(answer) => done(this, answer, cx),
                        Err(error) => setup.error = Some(error.to_string().into()),
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn install(&mut self, then: Option<String>, cx: &mut Context<Self>) {
        self.setup_call(
            "provider.install.start",
            None,
            Map::new(),
            move |this, started, cx| {
                if let Some(setup) = &mut this.setup {
                    setup.step = then.map(|method| Step::SignIn { started, method });
                }
                this.advance_setup(cx);
            },
            cx,
        );
    }

    fn cancel_install(&mut self, cx: &mut Context<Self>) {
        let operation = self
            .setup
            .as_ref()
            .and_then(|it| it.install.as_ref())
            .and_then(|it| it.get("operationId"))
            .cloned();
        if let Some(setup) = &mut self.setup {
            setup.step = None;
        }
        if let Some(operation) = operation.filter(Value::is_string) {
            let mut input = Map::new();
            input.insert("operationId".to_owned(), operation);
            self.setup_call("provider.install.cancel", None, input, |_, _, _| {}, cx);
        }
    }

    pub(super) fn remove_runtime(&mut self, cx: &mut Context<Self>) {
        self.setup_call(
            "provider.install.remove",
            None,
            Map::new(),
            |_, _, _| {},
            cx,
        );
    }

    /// Installs or updates first where needed, then signs in.
    fn connect_codex(&mut self, method: String, cx: &mut Context<Self>) {
        let Some(setup) = &self.setup else {
            return;
        };
        let state = setup.install.as_ref();
        let installed = state.is_some_and(|it| it["installedVersion"].is_string());
        if installed && !update_available(state) {
            self.sign_in_codex(method, cx);
        } else {
            self.install(Some(method), cx);
        }
    }

    /// The address of the environment's server is on this computer.
    fn is_local(environment: Option<&str>, cx: &App) -> bool {
        let session = Live::get(cx)
            .and_then(Live::data)
            .and_then(|data| data.environment(environment).ok())
            .and_then(|environment| environment.session());
        let url = session.and_then(|session| session.http().asset_address("/api/assets/address"));
        url.is_some_and(|url| matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))
    }

    fn sign_in_codex(&mut self, method: String, cx: &mut Context<Self>) {
        let local = Self::is_local(None, cx);
        let own = Live::get(cx)
            .and_then(Live::data)
            .and_then(|data| data.environments().first().and_then(|it| it.server_id()));
        let server = self.config()["environment"]["environmentId"]
            .as_str()
            .map(str::to_owned);
        let page = Live::get(cx)
            .and_then(Live::web_base_url)
            .unwrap_or("http://127.0.0.1")
            .to_owned();
        let id = self.setup.as_ref().map(|it| it.instance.clone());
        let Some(id) = id else {
            return;
        };
        let back = format!("{page}/settings/providers?instanceId={id}");
        let primary = own
            .filter(|own| !local && Some(own) != server.as_ref() && Self::is_local(Some(own), cx));
        let mut input = Map::new();
        input.insert("methodId".to_owned(), json!(method));
        if let (Some(primary), Some(server)) = (primary, server) {
            self.setup_call(
                "provider.chatgpt.reconnect-profile",
                None,
                input,
                move |this, profile, cx| this.hand_off(primary, server, back, profile, cx),
                cx,
            );
            return;
        }
        input.insert("returnUrl".to_owned(), json!(back));
        input.insert(
            "callbackMode".to_owned(),
            json!(if local { "server" } else { "client" }),
        );
        self.setup_call(
            "provider.auth.start",
            None,
            input,
            move |this, started, cx| {
                if let Some(setup) = &mut this.setup {
                    setup.awaiting = true;
                    // For a server elsewhere the person opens the page and pastes the answer.
                    setup.step =
                        text(&started, "flowId")
                            .filter(|_| local)
                            .map(|flow| Step::OpenPage {
                                flow: flow.to_owned(),
                            });
                }
                this.advance_setup(cx);
            },
            cx,
        );
    }

    /// Follows the sign-in on the app's own server, which this computer's browser can reach.
    fn hand_off(
        &mut self,
        primary: String,
        server: String,
        back: String,
        profile: Value,
        cx: &mut Context<Self>,
    ) {
        let Some(setup) = &mut self.setup else {
            return;
        };
        let id = setup.instance.clone();
        setup.handoff = Some(Handoff {
            watch: None,
            state: None,
            opened: false,
            imported: false,
        });
        let attempt = format!("native:{}", crate::live::commands::now_ms());
        let input = json!({
            "instanceId": id,
            "environmentId": server,
            "attemptId": attempt,
            "returnUrl": back,
            "profile": profile,
        });
        live::run(
            cx,
            move |data| async move {
                data.watch(Some(&primary), "provider.chatgpt.handoff.subscribe", input)
                    .await
            },
            move |this, watch, cx| {
                let Some(setup) = this.setup.as_mut().filter(|it| it.instance == id) else {
                    return;
                };
                match (watch, &mut setup.handoff) {
                    (Ok(watch), Some(handoff)) => {
                        handoff.watch = Some(watch);
                        setup.changed();
                        this.advance_setup(cx);
                    }
                    (Err(error), _) => {
                        setup.handoff = None;
                        setup.error = Some(error.to_string().into());
                    }
                    (Ok(_), None) => {}
                }
                cx.notify();
            },
        );
    }

    fn advance_handoff(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.setup.as_mut() else {
            return;
        };
        let Some(handoff) = setup.handoff.as_mut() else {
            return;
        };
        let Some(state) = handoff.state.clone() else {
            return;
        };
        if state["phase"] == "finished" {
            if !handoff.imported {
                handoff.imported = true;
                self.import_profile(state["profile"].clone(), cx);
            }
            return;
        }
        let auth = &state["state"];
        if matches!(phase(Some(auth)), "failed" | "cancelled") {
            let words = text(auth, "message")
                .unwrap_or("ChatGPT sign-in could not finish. Try again.")
                .to_owned();
            setup.handoff = None;
            setup.error = Some(words.into());
            return cx.notify();
        }
        if !handoff.opened
            && let Some(Some(url)) = settled_page(Some(auth), None)
            && super::auth::is_web_url(&url)
        {
            handoff.opened = true;
            cx.open_url(&url);
        }
    }

    fn import_profile(&mut self, profile: Value, cx: &mut Context<Self>) {
        let mut input = Map::new();
        input.insert("profile".to_owned(), profile);
        self.setup_call(
            "provider.chatgpt.import-profile",
            None,
            input,
            |this, _, cx| {
                if let Some(setup) = &mut this.setup {
                    setup.handoff = None;
                }
                this.look_again(cx);
            },
            cx,
        );
    }

    fn cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = &mut self.setup else {
            return;
        };
        setup.step = None;
        setup.awaiting = false;
        if setup.handoff.take().is_some() {
            return cx.notify();
        }
        let flow = self
            .auth
            .as_ref()
            .and_then(|it| it.state())
            .and_then(|it| it.get("flowId"))
            .cloned();
        if let Some(flow) = flow.filter(Value::is_string) {
            let mut input = Map::new();
            input.insert("flowId".to_owned(), flow);
            self.setup_call("provider.auth.cancel", None, input, |_, _, _| {}, cx);
        }
    }

    fn set_codex_mode(&mut self, id: &str, mode: &'static str, cx: &mut Context<Self>) {
        self.edit(
            id,
            |row| {
                let mut config = row.config().as_object().cloned().unwrap_or_default();
                config.insert("enabled".to_owned(), json!(true));
                config.insert("setupMode".to_owned(), json!(mode));
                let next = rules::with_field(&row.instance, "config", Some(Value::Object(config)));
                rules::with_field(&next, "enabled", Some(json!(true)))
            },
            cx,
        );
    }

    /// The "Runtime" row of Antigravity, with what its program is and can do.
    pub(super) fn antigravity_rows(
        &mut self,
        row: &Row,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(provider) = rules::live_provider(self.config(), &row.id).cloned() else {
            return Vec::new();
        };
        let Some(setup) = self.setup.as_ref().filter(|it| it.instance == row.id) else {
            return Vec::new();
        };
        let can_install = flag(&provider["setup"], "canInstall") == Some(true);
        let custom = text(row.config(), "binaryPath").is_some_and(|it| !it.trim().is_empty());
        let state = setup.install.as_ref();
        let installed = flag(&provider, "installed") == Some(true)
            || (!custom && state.is_some_and(|it| it["installedVersion"].is_string()));
        let now = phase(state);
        let active = is_running(now);
        let disabled = setup.pending || setup.broken.is_some();
        let mut line = runtime_line(state, false, installed, custom, row.enabled());
        if custom {
            line.push_str(" Uses the custom binary path below. Installation keeps that path.");
        }
        if !installed && !can_install {
            line.push_str(
                " Automatic installation unavailable. Set a binary path or use another environment.",
            );
        }
        let mut control = div().flex().items_center().justify_end().gap_2();
        let remove = state.and_then(|it| flag(it, "canRemove")) == Some(true);
        if remove && !active {
            control = control.child(
                IconButton::new("runtime-remove", IconName::Trash)
                    .label(copy::REMOVE_RUNTIME)
                    .tooltip(copy::REMOVE_RUNTIME)
                    .size(ButtonSize::IconSm)
                    .variant(ButtonVariant::Ghost)
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.question = Some(Question::RemoveRuntime);
                        cx.notify();
                    })),
            );
        }
        if active {
            control = control.child(
                outline("runtime-cancel", copy::CANCEL_INSTALLATION)
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_install(cx))),
            );
        } else if can_install {
            let label = if state.is_some_and(|it| it["installedVersion"].is_string()) {
                if update_available(state) {
                    copy::UPDATE_ANTIGRAVITY
                } else {
                    copy::REINSTALL_ANTIGRAVITY
                }
            } else if matches!(now, "failed" | "cancelled") {
                copy::RETRY_INSTALLATION
            } else if installed {
                copy::INSTALL_MANAGED
            } else {
                copy::INSTALL_ANTIGRAVITY
            };
            control = control.child(
                outline("runtime-install", label)
                    .disabled(disabled)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.install(None, cx))),
            );
        }
        let mut runtime = SettingsRow::new("instance-runtime-install", copy::RUNTIME)
            .description(line)
            .control(control);
        let message = state.filter(|_| !active).and_then(|it| text(it, "message"));
        if let Some(error) = setup.error.clone().or_else(|| setup.broken.clone()) {
            runtime = runtime.status(error);
        } else if let Some(message) = message {
            runtime = runtime.status(message.to_owned());
        }
        vec![runtime.into_any_element()]
    }

    /// The "ChatGPT account" row of the Codex that Ortres manages.
    pub(super) fn codex_rows(
        &mut self,
        row: &Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let provider = rules::live_provider(self.config(), &row.id).cloned();
        let provider = provider.unwrap_or_default();
        let can_auth = flag(&provider["setup"], "canAuthenticate") == Some(true);
        let Some(setup) = self.setup.as_ref().filter(|it| it.instance == row.id) else {
            return Vec::new();
        };
        if !can_auth {
            return vec![
                SettingsRow::new("instance-chatgpt", copy::CHATGPT_ACCOUNT)
                    .description(copy::PREPARING_SIGN_IN)
                    .into_any_element(),
            ];
        }
        let handoff = setup.handoff.as_ref();
        let handed = handoff
            .and_then(|it| it.state.as_ref())
            .filter(|it| it["phase"] == "auth")
            .map(|it| it["state"].clone());
        let auth = handed.or_else(|| {
            self.auth
                .as_ref()
                .filter(|it| it.instance() == row.id)
                .and_then(|it| it.state().cloned())
        });
        let auth_ref = auth.as_ref();
        let auth_phase = phase(auth_ref);
        let install = setup.install.as_ref();
        let installing = is_running(phase(install));
        let installed = install.is_some_and(|it| it["installedVersion"].is_string());
        let authenticated = text(&provider["auth"], "status") == Some("authenticated");
        let signing = handoff.is_some()
            || setup.awaiting && !authenticated
            || matches!(auth_phase, "starting" | "waiting" | "verifying");
        let blocked = setup.pending || setup.broken.is_some() || !row.enabled();
        let busy = setup.pending || signing || installing;
        let methods = auth_ref.map_or(&[][..], |it| list(it, "methods"));
        let saved = methods
            .iter()
            .any(|it| text(it, "id").is_some_and(|id| id.starts_with("chatgpt-profile:")));
        let url = settled_page(auth_ref, None).flatten();

        let description = if installing {
            runtime_line(install, true, installed, false, true)
        } else if signing || matches!(auth_phase, "failed" | "cancelled") {
            auth_ref
                .and_then(|it| text(it, "message"))
                .unwrap_or("Finish signing in in your browser.")
                .to_owned()
        } else if authenticated {
            "Signed in with ChatGPT.".to_owned()
        } else {
            "Use your ChatGPT subscription.".to_owned()
        };

        let mut control = div()
            .flex()
            .flex_wrap()
            .justify_end()
            .items_center()
            .gap_2();
        let id = row.id.clone();
        if signing {
            let label = if url.is_some() {
                copy::OPEN_SIGN_IN_PAGE
            } else {
                copy::SIGNING_IN
            };
            let open = url.clone();
            control = control
                .child(
                    outline("codex-open", label)
                        .disabled(blocked || url.is_none())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Some(url) = &open {
                                this.use_link(url.clone(), false, cx);
                            }
                        })),
                )
                .child(
                    ghost("codex-cancel", copy::CANCEL)
                        .disabled(setup.pending)
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_sign_in(cx)),
                        ),
                );
        } else if installing {
            control = control.child(
                ghost("codex-cancel-install", copy::CANCEL)
                    .disabled(setup.pending)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_install(cx))),
            );
        } else if authenticated {
            if installed && update_available(install) {
                control = control.child(
                    outline("codex-update", copy::UPDATE_CODEX)
                        .disabled(blocked || busy)
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.install(None, cx)),
                        ),
                );
            }
            control = control
                .child(
                    outline("codex-change", copy::CHANGE_ACCOUNT)
                        .disabled(blocked || busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_picker(cx))),
                )
                .child(
                    ghost("codex-disconnect", copy::DISCONNECT)
                        .disabled(blocked || busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.setup_call(
                                "provider.auth.logout",
                                None,
                                Map::new(),
                                |_, _, _| {},
                                cx,
                            );
                        })),
                );
        } else {
            let possible = installed || flag(&provider["setup"], "canInstall") == Some(true);
            let label = if setup.pending {
                copy::SETTING_UP
            } else if saved {
                copy::RECONNECT_ACCOUNT
            } else {
                copy::CONTINUE_WITH_CHATGPT
            };
            control = control.child(
                outline("codex-connect", label)
                    .disabled(blocked || busy || !possible)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if saved {
                            this.open_picker(cx);
                        } else {
                            this.connect_codex("chatgpt".to_owned(), cx);
                        }
                    })),
            );
            if saved {
                control = control.child(
                    ghost("codex-another", copy::DIFFERENT_ACCOUNT)
                        .disabled(blocked || busy)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.connect_codex(ANOTHER.to_owned(), cx);
                        })),
                );
            }
            control = control.child(
                ghost("codex-existing", copy::USE_EXISTING_CLI)
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.set_codex_mode(&id, "existing", cx);
                    })),
            );
        }
        let mut account = SettingsRow::new("instance-chatgpt", copy::CHATGPT_ACCOUNT)
            .description(description)
            .control(control);
        let failed = install
            .filter(|_| phase(install) == "failed")
            .and_then(|it| text(it, "message"))
            .map(|it| SharedString::from(it.to_owned()));
        if let Some(error) = setup
            .error
            .clone()
            .or_else(|| setup.broken.clone())
            .or(failed)
        {
            account = account.status(error);
        }
        let mut rows = vec![account.into_any_element()];
        if handoff.is_none() && auth_phase == "waiting" && url.is_some() {
            let state = self.form.draft(
                "auth-callback",
                TextField::secret(""),
                window,
                cx,
                |this, _, cx| this.send_callback(cx),
            );
            let empty = self.form.value("auth-callback", cx).trim().is_empty();
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_4()
                    .pb_3()
                    .text_sm()
                    .child(copy::PASTE_FINAL_URL)
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(row_input(
                                "auth-callback",
                                state,
                                copy::PASTE_FINAL_URL,
                                blocked,
                            ))
                            .child(
                                outline("codex-callback", copy::CONNECT)
                                    .disabled(blocked || empty)
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.send_callback(cx);
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }
        rows
    }

    /// The paths of a managed Codex, which Ortres chooses.
    pub(super) fn managed_paths(&self, row: &Row) -> Vec<SettingsRow> {
        let provider = rules::live_provider(self.config(), &row.id);
        let paths = provider
            .map(|it| it["runtimePaths"].clone())
            .unwrap_or_default();
        let binary = self
            .setup
            .as_ref()
            .and_then(|it| it.install.as_ref())
            .and_then(|it| text(it, "executablePath"))
            .unwrap_or("Not installed")
            .to_owned();
        let shown = |key: &str, missing: &str| text(&paths, key).unwrap_or(missing).to_owned();
        let home = shown("homePath", "Unavailable");
        let shadow = text(&paths, "shadowHomePath");
        vec![
            SettingsRow::new("managed-binary", "Binary path")
                .description("Selected by Ortres.")
                .status(binary),
            SettingsRow::new("managed-home", "CODEX_HOME path")
                .description("Shared Codex config, sessions, and state.")
                .status(home),
            SettingsRow::new("managed-shadow", "Shadow home path")
                .description(if shadow.is_some() {
                    "Account-specific home sharing the Codex state above."
                } else {
                    "This instance uses the shared Codex home directly."
                })
                .status(shown("shadowHomePath", "Not used")),
        ]
    }

    fn open_picker(&mut self, cx: &mut Context<Self>) {
        let first = self.profiles().first().map(|(id, ..)| id.clone());
        if let Some(setup) = &mut self.setup {
            setup.picker = Some(first.unwrap_or_else(|| ANOTHER.to_owned()));
        }
        cx.notify();
    }

    /// The saved ChatGPT accounts: id, name and whether it can be removed.
    fn profiles(&self) -> Vec<(String, String, bool)> {
        let state = self.auth.as_ref().and_then(|it| it.state());
        state
            .map_or(&[][..], |it| list(it, "methods"))
            .iter()
            .filter_map(|method| {
                let id = text(method, "id")?;
                id.starts_with("chatgpt-profile:").then(|| {
                    let name = text(method, "name").unwrap_or(id).to_owned();
                    (id.to_owned(), name, flag(method, "canRemove") == Some(true))
                })
            })
            .collect()
    }

    pub(super) fn close_picker(&mut self, cx: &mut Context<Self>) {
        if let Some(setup) = &mut self.setup {
            setup.picker = None;
        }
        cx.notify();
    }

    pub(super) fn picker_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let chosen = self.setup.as_ref()?.picker.clone()?;
        let profiles = self.profiles();
        let mut choices: Vec<(String, String)> = profiles
            .iter()
            .map(|(id, name, _)| (id.clone(), name.clone()))
            .collect();
        choices.push((ANOTHER.to_owned(), copy::DIFFERENT_ACCOUNT.to_owned()));
        let removable = profiles.iter().any(|(id, _, can)| *id == chosen && *can);
        let body = div().flex().flex_col().gap_2().px_6().pb_4().children(
            choices.into_iter().enumerate().map(|(at, (id, name))| {
                Button::new(format!("chatgpt-account-{at}"))
                    .label(name)
                    .variant(if id == chosen {
                        ButtonVariant::Default
                    } else {
                        ButtonVariant::Outline
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(setup) = &mut this.setup {
                            setup.picker = Some(id.clone());
                        }
                        cx.notify();
                    }))
            }),
        );
        let mut footer = div().flex().justify_end().gap_2();
        if removable {
            let remove = chosen.clone();
            footer = footer.child(ghost("chatgpt-remove", copy::REMOVE_CONNECTION).on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let mut input = Map::new();
                    input.insert("methodId".to_owned(), json!(remove));
                    this.close_picker(cx);
                    this.setup_call("provider.auth.removeMethod", None, input, |_, _, _| {}, cx);
                }),
            ));
        }
        footer = footer.child(
            Button::new("chatgpt-continue")
                .label(copy::CONTINUE_WITH_CHATGPT)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let known = this.profiles().iter().any(|(id, ..)| *id == chosen);
                    let method = if known {
                        chosen.clone()
                    } else {
                        ANOTHER.to_owned()
                    };
                    this.close_picker(cx);
                    this.connect_codex(method, cx);
                })),
        );
        let close = cx.listener(|this, _: &bool, _, cx| this.close_picker(cx));
        Some(
            Dialog::new("chatgpt-accounts")
                .open(true)
                .title(copy::RECONNECT_CHATGPT)
                .description(copy::RECONNECT_DESCRIPTION)
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .child(body)
                .footer(footer)
                .into_any_element(),
        )
    }

    pub(super) fn runtime_removal(&self) -> (String, String, &'static str) {
        (
            copy::REMOVE_RUNTIME_TITLE.to_owned(),
            format!(
                "Remove the downloaded Antigravity runtime from {}? Google sign-in and thread history are kept.",
                self.environment_label()
            ),
            copy::REMOVE,
        )
    }
}

fn update_available(state: Option<&Value>) -> bool {
    state.is_some_and(|it| {
        it["installedVersion"].is_string()
            && text(it, "source") != Some("local")
            && it["version"].is_string()
            && it["version"] != it["installedVersion"]
    })
}

fn outline(id: &'static str, label: &'static str) -> Button {
    Button::new(id)
        .label(label)
        .variant(ButtonVariant::Outline)
        .size(ButtonSize::Sm)
}

fn ghost(id: &'static str, label: &'static str) -> Button {
    Button::new(id)
        .label(label)
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::Sm)
}
