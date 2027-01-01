//! The GitHub account at the foot of the rail (`AppRailAccountButton.tsx`): its picture once the
//! server says who is signed in, and a popover to sign in with a code, see the accounts and sign
//! out.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::live::Live;
use crate::live::commands::holds;
use crate::screens::thread::timeline::clock::Clock;
use crate::theme::Theme;

const LABEL: &str = "GitHub account";
const HOST: &str = "github.com";
const REVOKE_URL: &str = "https://github.com/settings/apps/authorizations";
const MAX_PICTURE_BYTES: usize = 1024 * 1024;
const PICTURE_TIMEOUT: Duration = Duration::from_secs(30);

/// A sign in with a device code, from its start to the approval on GitHub.
#[derive(Clone, PartialEq, Eq)]
enum SignIn {
    Starting,
    Waiting {
        code: String,
        url: String,
        expires: i64,
    },
    Failed(String),
}

#[derive(Default)]
pub struct Account {
    /// What the server last said about GitHub.
    github: Option<GitHub>,
    error: Option<String>,
    sign_in: Option<SignIn>,
    signing_out: bool,
    sign_out_error: Option<String>,
    login: Option<String>,
    picture: Option<Arc<Image>>,
    /// The server's host settings when the account was last asked for. Signing in or out
    /// changes them, and so does a new connection.
    asked: Option<Value>,
    _live: Option<Subscription>,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct GitHub {
    connected: bool,
    login: Option<String>,
    host: Option<String>,
    picture: Option<String>,
    detail: Option<String>,
    /// The server can sign in with a device code.
    app_sign_in: bool,
    /// Host, account and whether it is the active one, of every signed in login.
    accounts: Vec<(String, String, bool)>,
}

/// `railAccountView` over the answer of `server.discoverSourceControl`.
fn github(discovery: &Value) -> Option<GitHub> {
    let items = discovery.get("sourceControlProviders")?.as_array()?;
    let item = items.iter().find(|item| item["kind"] == "github")?;
    let auth = &item["auth"];
    // Some fields come bare, others as an `Option`.
    let text = |value: &Value| {
        let text = value.as_str().or_else(|| value["value"].as_str());
        text.map(str::to_owned)
    };
    let connected = auth["status"] == "authenticated";
    let accounts = auth["accounts"].as_array().into_iter().flatten();
    let mut accounts: Vec<(String, String, bool)> = accounts
        .filter(|entry| entry["authenticated"] == true)
        .filter_map(|entry| {
            let (host, account) = (text(&entry["host"])?, text(&entry["account"])?);
            Some((host, account, entry["active"] == true))
        })
        .collect();
    accounts.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| (&a.0, &a.1).cmp(&(&b.0, &b.1))));
    Some(GitHub {
        connected,
        login: text(&auth["account"]).filter(|_| connected),
        host: text(&auth["host"]),
        picture: text(&auth["avatarUrl"]),
        detail: text(&auth["detail"]),
        app_sign_in: item["appSignIn"] == true,
        accounts,
    })
}

impl Account {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            _live: Some(cx.observe_global::<Live>(Self::read)),
            ..Self::default()
        };
        this.read(cx);
        this
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        let Some(config) = Live::get(cx).and_then(Live::server_config) else {
            self.asked = None;
            return;
        };
        let hosts = config["settings"]["sourceControlHosts"].clone();
        if self.asked.as_ref() == Some(&hosts) {
            return;
        }
        self.asked = Some(hosts);
        self.ask(cx);
    }

    fn ask(&mut self, cx: &mut Context<Self>) {
        let asked = self.asked.clone();
        let payload = json!({});
        crate::live::call(
            cx,
            "server.discoverSourceControl",
            payload,
            move |this: &mut Self, answer, cx| {
                // A newer question owns the picture by now.
                if this.asked != asked {
                    return;
                }
                this.error = answer.as_ref().err().map(ToString::to_string);
                let found = answer.ok().as_ref().and_then(github);
                let picture = found.as_ref().filter(|it| it.connected);
                let picture = picture.and_then(|it| it.picture.clone());
                this.login = found.as_ref().and_then(|it| it.login.clone());
                this.github = found;
                this.picture = None;
                cx.notify();
                if let Some(url) = picture {
                    this.load(url, cx);
                }
            },
        );
    }

    fn start_sign_in(&mut self, cx: &mut Context<Self>) {
        self.sign_in = Some(SignIn::Starting);
        let input = json!({ "provider": "github", "host": HOST });
        crate::live::call(
            cx,
            "sourceControl.signInStart",
            input.clone(),
            move |this: &mut Self, result, cx| {
                // A cancel owns the state by now.
                if this.sign_in != Some(SignIn::Starting) {
                    return;
                }
                cx.notify();
                let prompt = match result {
                    Ok(prompt) => prompt,
                    Err(error) => {
                        this.sign_in = Some(SignIn::Failed(error.to_string()));
                        return;
                    }
                };
                let word = |key: &str| prompt[key].as_str().unwrap_or_default().to_owned();
                let waiting = SignIn::Waiting {
                    code: word("userCode"),
                    url: word("verificationUri"),
                    expires: prompt["expiresAt"].as_f64().unwrap_or_default() as i64,
                };
                this.sign_in = Some(waiting.clone());
                crate::live::call(
                    cx,
                    "sourceControl.signInWait",
                    input,
                    move |this: &mut Self, result, cx| {
                        if this.sign_in.as_ref() != Some(&waiting) {
                            return;
                        }
                        match result {
                            Ok(_) => {
                                this.sign_in = None;
                                this.ask(cx);
                            }
                            Err(error) => {
                                this.sign_in = Some(SignIn::Failed(error.to_string()));
                            }
                        }
                        cx.notify();
                    },
                );
            },
        );
        cx.notify();
    }

    fn cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        self.sign_in = None;
        let input = json!({ "provider": "github", "host": HOST });
        crate::live::call(
            cx,
            "sourceControl.signInCancel",
            input,
            |_: &mut Self, _, _| {},
        );
        cx.notify();
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        let host = self.github.as_ref().and_then(|it| it.host.clone());
        let host = host.unwrap_or_else(|| HOST.to_owned());
        self.signing_out = true;
        self.sign_out_error = None;
        crate::live::call(
            cx,
            "sourceControl.signOut",
            json!({ "provider": "github", "host": host }),
            |this: &mut Self, result, cx| {
                this.signing_out = false;
                match result {
                    Ok(_) => this.ask(cx),
                    Err(error) => this.sign_out_error = Some(error.to_string()),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn settings_link(popover: WeakEntity<PopoverState>) -> Button {
        Button::new("account-settings")
            .outline()
            .label("Open Settings")
            .on_click(move |_, window, cx| {
                let _ = popover.update(cx, |popover, cx| popover.dismiss(window, cx));
                crate::shell::navigate("/settings/source-control", cx);
            })
    }

    fn panel(&self, popover: WeakEntity<PopoverState>, cx: &mut Context<Self>) -> Div {
        match self.github.as_ref() {
            Some(github) if github.connected => self.signed_in(github, popover, cx),
            _ => self.signed_out(popover, cx),
        }
    }

    fn signed_in(
        &self,
        github: &GitHub,
        popover: WeakEntity<PopoverState>,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = &Theme::installed(cx).colors;
        let (quiet, red) = (colors.muted_foreground, colors.destructive);
        let quietly = |text: String| div().text_xs().text_color(quiet).child(text);
        let title = match &github.login {
            Some(login) => format!("Signed in as @{login}"),
            None => "Signed in to GitHub".to_owned(),
        };
        let accounts = (github.accounts.len() > 1).then(|| {
            let rows = github.accounts.iter().map(|(host, account, is_active)| {
                h_flex()
                    .justify_between()
                    .gap_2()
                    .text_xs()
                    .child(format!("@{account} {host}"))
                    .when(*is_active, |row| {
                        row.child(div().text_color(quiet).child("Active"))
                    })
            });
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(quietly("Connected accounts".to_owned()))
                .children(rows)
        });
        let sign_out = Button::new("account-sign-out")
            .outline()
            .label("Sign out")
            .loading(self.signing_out)
            .disabled(self.signing_out || !holds(cx, "settings:write"))
            .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx)));
        let manage = Button::new("account-manage")
            .ghost()
            .label("Manage on GitHub")
            .on_click(|_, _, cx| cx.open_url(REVOKE_URL));
        let host = github.host.as_ref().map(|host| format!("Host: {host}"));
        let failure = self.sign_out_error.clone();
        div()
            .flex()
            .flex_col()
            .w_72()
            .gap_3()
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
            .children(host.map(quietly))
            .children(github.detail.clone().map(quietly))
            .children(accounts)
            .children(failure.map(|error| div().text_xs().text_color(red).child(error)))
            .child(h_flex().justify_between().child(sign_out).child(manage))
            .child(Self::settings_link(popover))
    }

    fn signed_out(&self, popover: WeakEntity<PopoverState>, cx: &mut Context<Self>) -> Div {
        let colors = &Theme::installed(cx).colors;
        let (quiet, red) = (colors.muted_foreground, colors.destructive);
        let quietly = |text: String| div().text_xs().text_color(quiet).child(text);
        let panel = div().flex().flex_col().w_72().gap_3();
        if self.github.is_none() && self.error.is_none() {
            return panel.child(quietly("Checking GitHub…".to_owned()));
        }
        let github = self.github.as_ref();
        let panel = panel
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Not signed in to GitHub"),
            )
            .children(github.and_then(|it| it.detail.clone()).map(quietly))
            .children(self.error.clone().map(quietly));
        if !github.is_some_and(|it| it.app_sign_in) {
            let how = "Run gh auth login on the server host, or add a token in Settings → \
                       Source control & issues.";
            return panel
                .child(quietly(how.to_owned()))
                .child(Self::settings_link(popover));
        }
        if let Some(SignIn::Waiting { code, url, expires }) = &self.sign_in {
            return panel.child(self.waiting(code, url, *expires, cx));
        }
        let failed = match &self.sign_in {
            Some(SignIn::Failed(reason)) => Some(reason.clone()),
            _ => None,
        };
        let label = if failed.is_some() {
            "Try again"
        } else {
            "Sign in with GitHub"
        };
        let is_starting = self.sign_in == Some(SignIn::Starting);
        let why = "A far higher GitHub API rate limit than a personal token or gh login.";
        panel
            .child(quietly(why.to_owned()))
            .children(failed.map(|reason| div().text_xs().text_color(red).child(reason)))
            .child(
                Button::new("account-sign-in")
                    .primary()
                    .label(label)
                    .loading(is_starting)
                    .disabled(is_starting || !holds(cx, "settings:write"))
                    .on_click(cx.listener(|this, _, _, cx| this.start_sign_in(cx))),
            )
    }

    /// The code to enter on GitHub. Only a click copies it or opens the browser.
    fn waiting(&self, code: &str, url: &str, expires: i64, cx: &mut Context<Self>) -> Div {
        let colors = &Theme::installed(cx).colors;
        let (quiet, muted) = (colors.muted_foreground, colors.muted);
        let quietly = |text: String| div().text_xs().text_color(quiet).child(text);
        let copy = |code: String| ClipboardItem::new_string(code);
        let (copied, opened, url) = (code.to_owned(), code.to_owned(), url.to_owned());
        let expires = Clock::new("").day_aware(expires, expires);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_lg()
            .bg(muted)
            .child(quietly(
                "Approve the app on GitHub to finish signing in.".to_owned(),
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().text_lg().child(code.to_owned()))
                    .child(
                        Button::new("account-copy-code")
                            .ghost()
                            .label("Copy code")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(copy(copied.clone()));
                            }),
                    ),
            )
            .child(
                Button::new("account-open-github")
                    .primary()
                    .label("Copy code & open GitHub")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(copy(opened.clone()));
                        cx.open_url(&url);
                    }),
            )
            .child(
                h_flex()
                    .justify_between()
                    .gap_2()
                    .child(
                        // Wraps, so that Cancel stays inside the popover.
                        div().flex_1().min_w_0().child(quietly(format!(
                            "Waiting for approval · code expires at {expires}"
                        ))),
                    )
                    .child(
                        Button::new("account-cancel-sign-in")
                            .ghost()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_sign_in(cx))),
                    ),
            )
    }

    fn load(&self, url: String, cx: &mut Context<Self>) {
        let Some(data) = Live::get(cx).and_then(Live::data).cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let session = data.environment(None).ok().and_then(|held| held.session());
            let Some(session) = session else {
                return;
            };
            let file = session
                .http()
                .picture(&url, MAX_PICTURE_BYTES, PICTURE_TIMEOUT);
            let Ok(bytes) = file.await else {
                return;
            };
            let format = match bytes.get(..3) {
                Some(b"\x89PN") => ImageFormat::Png,
                Some(b"\xff\xd8\xff") => ImageFormat::Jpeg,
                Some(b"GIF") => ImageFormat::Gif,
                Some(b"RIF") => ImageFormat::Webp,
                _ => return,
            };
            let image = Arc::new(Image::from_bytes(format, bytes));
            let _ = this.update(cx, |this, cx| {
                this.picture = Some(image);
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for Account {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = &Theme::installed(cx).colors;
        let mark = match (&self.picture, &self.login) {
            (Some(picture), _) => img(Arc::clone(picture))
                .size(px(22.))
                .rounded_full()
                .into_any_element(),
            (None, Some(login)) => div()
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(colors.secondary)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .child(login.chars().take(1).collect::<String>().to_uppercase())
                .into_any_element(),
            (None, None) => Icon::new(IconName::UserRound)
                .size(super::rail::ICON_SIZE)
                .text_color(colors.sidebar_muted_foreground)
                .into_any_element(),
        };
        let trigger = Button::new("rail-account")
            .ghost()
            .size_8()
            .p_0()
            .child(mark)
            .accessibility_label(LABEL)
            .tooltip(LABEL);
        let view = cx.weak_entity();
        h_flex().w_full().justify_center().child(
            Popover::new("rail-account-menu")
                .anchor(Anchor::BottomLeft)
                .trigger(trigger)
                .content(move |_, _, cx| {
                    let popover = cx.entity().downgrade();
                    view.update(cx, |this, cx| this.panel(popover, cx).into_any_element())
                        .unwrap_or_else(|_| Empty.into_any_element())
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::Mutex;

    use core::prelude::v1::test;
    use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

    use gpui_kit::test::TestWindowExt as _;

    use super::*;
    use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};

    type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

    /// A server signed in as the login its settings hold.
    #[derive(Default)]
    struct Server(Mutex<&'static str>, Mutex<Vec<String>>);

    impl EnvironmentTransport for Server {
        fn status(&self) -> ConnectionStatus {
            ConnectionStatus::Connected
        }
        fn server_config(&self) -> Option<Arc<Value>> {
            let login = *self.0.lock().ok()?;
            let hosts = json!({ "github": { "signIns": { "github.com": login } } });
            Some(Arc::new(
                json!({ "settings": { "sourceControlHosts": hosts } }),
            ))
        }
        fn call(&self, method: String, _: Value) -> Reply<Value> {
            if let Ok(mut calls) = self.1.lock() {
                calls.push(method.clone());
            }
            match method.as_str() {
                "sourceControl.signInStart" => {
                    let prompt = json!({ "userCode": "AB12-CD34",
                        "verificationUri": "https://github.com/login/device", "expiresAt": 0 });
                    return Box::pin(async move { Ok(prompt) });
                }
                // Nobody approves the code in a test.
                "sourceControl.signInWait" => return Box::pin(std::future::pending()),
                "sourceControl.signInCancel" => return Box::pin(async { Ok(json!({})) }),
                "sourceControl.signOut" => {
                    if let Ok(mut login) = self.0.lock() {
                        *login = "";
                    }
                    return Box::pin(async { Ok(json!({})) });
                }
                _ => {}
            }
            let login = self.0.lock().map_or("", |login| *login);
            let status = if login.is_empty() {
                "unauthenticated"
            } else {
                "authenticated"
            };
            let auth = json!({ "status": status, "account": login });
            let github = json!({ "kind": "github", "appSignIn": true, "auth": auth });
            Box::pin(async move { Ok(json!({ "sourceControlProviders": [github] })) })
        }
        fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
            Box::pin(async { Err(RpcError::Disconnected) })
        }
    }

    #[gpui_kit::test]
    fn the_rail_follows_a_sign_out_and_a_sign_in(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let server = Arc::new(Server(Mutex::new("octocat"), Mutex::default()));
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
        cx.update(|cx| cx.set_global(Live::with_data(Arc::new(data))));
        let account = cx.update(|cx| cx.new(Account::new));
        for login in ["octocat", "", "hubot"] {
            *server.0.lock().unwrap() = login;
            cx.update(|cx| cx.update_global::<Live, _>(|_, _| {}));
            cx.run_until_parked();
            let shown = account.read_with(cx, |account, _| account.login.clone());
            assert_eq!(shown.as_deref().unwrap_or_default(), login);
        }
    }

    #[gpui_kit::test]
    fn the_popover_signs_out_and_signs_in_with_a_code(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let server = Arc::new(Server(Mutex::new("octocat"), Mutex::default()));
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
            cx.set_global(Theme::light());
            cx.set_global(Live::with_data(Arc::new(data)));
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let account = cx.new(Account::new);
            gpui_kit::component::Root::new(account, window, cx)
        });
        let click = |cx: &mut VisualTestContext, id: &'static str| {
            cx.update(|window, cx| window.click(id, cx));
            for _ in 0..3 {
                cx.run_until_parked();
                cx.update(|window, cx| window.render_frame(cx));
            }
        };
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));

        click(cx, "rail-account");
        click(cx, "account-sign-out");
        let called = |method: &str| server.1.lock().unwrap().iter().any(|it| it == method);
        assert!(called("sourceControl.signOut"));

        click(cx, "account-sign-in");
        assert!(called("sourceControl.signInStart") && called("sourceControl.signInWait"));
        assert_eq!(cx.opened_url(), None, "the browser waits for a click");
        assert!(cx.read_from_clipboard().is_none());
        click(cx, "account-open-github");
        let url = "https://github.com/login/device";
        assert_eq!(cx.opened_url().as_deref(), Some(url));
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("AB12-CD34"));
        click(cx, "account-cancel-sign-in");
        assert!(called("sourceControl.signInCancel"));
    }
}
