//! The GitHub account at the foot of the rail (`AppRailAccountButton.tsx`): its picture once the
//! server says who is signed in. The account is managed on the source control page.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::h_flex;
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::*;
use serde_json::{Value, json};

use crate::live::Live;
use crate::theme::Theme;

const LABEL: &str = "GitHub account";
const MAX_PICTURE_BYTES: usize = 1024 * 1024;
const PICTURE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Account {
    login: Option<String>,
    picture: Option<Arc<Image>>,
    /// The server's host settings when the account was last asked for. Signing in or out
    /// changes them, and so does a new connection.
    asked: Option<Value>,
    _live: Option<Subscription>,
}

/// The signed in login and the address of its picture, from `server.discoverSourceControl`.
fn github(discovery: &Value) -> Option<(Option<String>, Option<String>)> {
    let items = discovery.get("sourceControlProviders")?.as_array()?;
    let auth = items
        .iter()
        .find(|item| item["kind"] == "github")?
        .get("auth")?;
    if auth["status"] != "authenticated" {
        return None;
    }
    let account = &auth["account"];
    let login = account.as_str().or_else(|| account["value"].as_str());
    let picture = auth["avatarUrl"].as_str();
    Some((login.map(str::to_owned), picture.map(str::to_owned)))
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
        self.asked = Some(hosts.clone());
        let payload = json!({});
        crate::live::call(
            cx,
            "server.discoverSourceControl",
            payload,
            move |this: &mut Self, answer, cx| {
                // A newer question owns the picture by now.
                if this.asked.as_ref() != Some(&hosts) {
                    return;
                }
                let found = answer.ok().as_ref().and_then(github);
                let (login, picture) = found.unwrap_or_default();
                this.login = login;
                this.picture = None;
                cx.notify();
                if let Some(url) = picture {
                    this.load(url, cx);
                }
            },
        );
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
                .size_6()
                .rounded_full()
                .into_any_element(),
            (None, Some(login)) => div()
                .size_6()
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
                .size_5()
                .text_color(colors.sidebar_muted_foreground)
                .into_any_element(),
        };
        h_flex().w_full().justify_center().child(
            Button::new("rail-account")
                .ghost()
                .size_8()
                .p_0()
                .child(mark)
                .accessibility_label(LABEL)
                .tooltip(LABEL)
                .on_click(|_, _, cx| crate::shell::navigate("/settings/source-control", cx)),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::Mutex;

    use core::prelude::v1::test;
    use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

    use super::*;
    use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};

    type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

    /// A server signed in as the login its settings hold.
    #[derive(Default)]
    struct Server(Mutex<&'static str>);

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
        fn call(&self, _: String, _: Value) -> Reply<Value> {
            let login = self.0.lock().map_or("", |login| *login);
            let status = if login.is_empty() {
                "unauthenticated"
            } else {
                "authenticated"
            };
            let auth = json!({ "status": status, "account": login });
            let github = json!({ "kind": "github", "auth": auth });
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
        let server = Arc::new(Server(Mutex::new("octocat")));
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
}
