//! The plugin manager (`M3PluginSlotHost.tsx`), over the server's `/api/m3-plugins`. A plugin's
//! own pages are web pages in frames, which this app cannot draw, so their buttons are not here.

mod list;
mod strings;
#[cfg(test)]
mod tests;
mod view;

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::data::Data;
use crate::live::Live;
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::input::input_state;

pub use strings::PLUGINS;

const TIMEOUT: Duration = Duration::from_secs(30);
/// An install can clone a repository.
const CHANGE_TIMEOUT: Duration = Duration::from_secs(180);
const ROUTE: [&str; 2] = ["api", "m3-plugins"];

/// One request to the plugins of the app's own server. `Err` is what to tell the user.
async fn ask(
    data: Arc<Data>,
    action: Option<&'static str>,
    body: Option<Value>,
    fallback: &'static str,
) -> Result<Value, String> {
    let environment = data.environment(None).map_err(|error| error.to_string())?;
    let session = environment.session().ok_or(fallback)?;
    let mut route = ROUTE.to_vec();
    route.extend(action);
    let post = action.is_some();
    let timeout = if post { CHANGE_TIMEOUT } else { TIMEOUT };
    let (status, answer) = session
        .http()
        .answered(post, &route, body.as_ref(), timeout)
        .await
        .map_err(|error| error.to_string())?;
    let done = action.is_none() || answer.get("ok") == Some(&Value::Bool(true));
    if (200..300).contains(&status) && done {
        Ok(answer)
    } else {
        Err(list::failure(status, &answer, fallback))
    }
}

struct Held(Entity<Plugins>);

impl Global for Held {}

/// The plugins of the server, and the body of their dialog.
pub struct Plugins {
    list: list::List,
    /// Why the list could not be read, so that nothing claims there are no plugins.
    failed: Option<String>,
    busy: bool,
    /// Read once since the server came.
    asked: bool,
    source: Entity<InputState>,
    link: bool,
    _typed: Subscription,
    _live: Subscription,
}

/// The one for the whole app.
pub fn global(window: &mut Window, cx: &mut App) -> Entity<Plugins> {
    if let Some(held) = cx.try_global::<Held>() {
        return held.0.clone();
    }
    let plugins = cx.new(|cx| Plugins::new(window, cx));
    cx.set_global(Held(plugins.clone()));
    plugins
}

/// Opens the manager, which reads the list again.
pub fn open(window: &mut Window, cx: &mut App) {
    let body = global(window, cx);
    body.update(cx, |this, cx| this.fetch(cx));
    open_with_content(window, cx, move |dialog, _, cx| {
        let theme = Theme::installed(cx);
        dialog
            .w(px(672.))
            .p_0()
            .rounded(theme.sizes.radius_2xl)
            .bg(theme.colors.popover)
            .close_button(true)
            .child(body.clone())
    });
}

impl Plugins {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let source = input_state(window, cx, strings::SOURCE);
        let typed = cx.subscribe(&source, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let mut this = Self {
            list: list::List::default(),
            failed: None,
            busy: false,
            asked: false,
            source,
            link: false,
            _typed: typed,
            _live: cx.observe_global::<Live>(Self::arrived),
        };
        this.arrived(cx);
        this
    }

    fn arrived(&mut self, cx: &mut Context<Self>) {
        if !self.asked && Live::get(cx).and_then(Live::server_config).is_some() {
            self.asked = true;
            self.fetch(cx);
        }
    }

    pub fn active_count(&self) -> usize {
        self.list.plugins.iter().filter(|it| it.active()).count()
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        let Some(data) = Live::get(cx).and_then(Live::data).cloned() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let answer = ask(data, None, None, strings::ACTION_FAILED).await;
            let _ = this.update(cx, |this, cx| {
                this.take(answer);
                cx.notify();
            });
        })
        .detach();
    }

    fn take(&mut self, answer: Result<Value, String>) {
        let read = answer.and_then(|answer| {
            serde_json::from_value::<list::List>(answer).map_err(|error| error.to_string())
        });
        match read {
            Ok(list) => {
                self.failed = None;
                self.list = list;
            }
            Err(error) => self.failed = Some(error),
        }
    }

    /// One change, then the list again. A failure is a toast titled `fallback`.
    fn change(
        &mut self,
        action: &'static str,
        body: Option<Value>,
        fallback: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(data) = Live::get(cx).and_then(Live::data).cloned() else {
            return;
        };
        self.busy = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let done = ask(data.clone(), Some(action), body, fallback).await;
            let listed = ask(data, None, None, strings::ACTION_FAILED).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                this.take(listed);
                match done {
                    Ok(_) if action == "install" => {
                        this.source
                            .update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    Ok(_) if action == "reload" => {
                        window.push_notification(Notification::success(strings::RELOADED), cx);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        let note = Notification::error(error).title(fallback);
                        window.push_notification(note, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source.read(cx).value().trim().to_owned();
        if source.is_empty() {
            return;
        }
        let body = json!({ "source": source, "link": self.link });
        self.change("install", Some(body), strings::INSTALL_FAILED, window, cx);
    }
}
