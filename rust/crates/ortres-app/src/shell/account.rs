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
    /// Asked once for each connection.
    asked: bool,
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
        if Live::get(cx).and_then(Live::server_config).is_none() {
            self.asked = false;
            return;
        }
        if self.asked {
            return;
        }
        self.asked = true;
        let payload = json!({});
        crate::live::call(
            cx,
            "server.discoverSourceControl",
            payload,
            |this: &mut Self, answer, cx| {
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
