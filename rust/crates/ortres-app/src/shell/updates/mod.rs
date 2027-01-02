//! Updates (U8), at the foot of the sidebar: the providers the server can update, and how the
//! latest update went. The server does the updating, and only after the user confirms. Above
//! them stands a new version of the app itself, which `app::update_offer` downloads and installs
//! on a click.

pub mod rules;
pub mod strings;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Icon;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use self::rules::{Candidate, Pill, Tone};
use crate::app::update_offer::{self, Label, Offer};
use crate::data::PROVIDERS_MANAGE;
use crate::live::Live;
use crate::live::commands::{Question, ask, holds, reason};
use crate::theme::Theme;
use crate::ui::Control as _;
use crate::ui::{IconButton, Spinner};

pub const SCREEN_ID: &str = "U8";
pub const IMPLEMENTED: bool = true;

/// The notice is part of the sidebar, so this address shows the thread page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// How long a success stays.
const SUCCESS_VISIBLE: Duration = Duration::from_secs(3);

pub struct Updates {
    config: Option<Arc<Value>>,
    can_manage: bool,
    /// Results that finished before the app first looked are old news.
    since: Option<String>,
    dismissed: HashSet<String>,
    /// Updates this view asked for and still waits on, and what the others said.
    waiting: usize,
    runs: Vec<Result<Option<String>, String>>,
    /// Recorded data is never replaced by the server's.
    fixed: bool,
    hide: Option<(Vec<String>, Task<()>)>,
    /// The providers are being asked for their versions.
    checking: bool,
    _live: Option<Subscription>,
    _app_update: Option<Subscription>,
}

fn providers(config: Option<&Value>) -> &[Value] {
    config
        .and_then(|config| config.get("providers"))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

impl Updates {
    fn empty() -> Self {
        Self {
            config: None,
            can_manage: false,
            since: None,
            dismissed: HashSet::new(),
            waiting: 0,
            runs: Vec::new(),
            fixed: false,
            hide: None,
            checking: false,
            _live: None,
            _app_update: None,
        }
    }

    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty();
        this._live = Some(cx.observe_global::<Live>(Self::read));
        this._app_update = Some(cx.observe_global::<Offer>(|_, cx| cx.notify()));
        this.read(cx);
        this
    }

    /// The recorded notice, for pictures and tests.
    pub fn recorded(cx: &mut Context<Self>) -> Self {
        let mut this = Self::empty();
        this.config = serde_json::from_str(include_str!("fixture.json"))
            .ok()
            .map(Arc::new);
        this.can_manage = true;
        this.fixed = true;
        this.since = Some(String::new());
        cx.notify();
        this
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        if self.fixed {
            return;
        }
        let config = Live::get(cx).and_then(Live::server_config);
        let can_manage = holds(cx, PROVIDERS_MANAGE);
        let same = match (&self.config, &config) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        if same && can_manage == self.can_manage {
            return;
        }
        self.config = config;
        self.can_manage = can_manage;
        if self.since.is_none() && !providers(self.config.as_deref()).is_empty() {
            let latest = providers(self.config.as_deref())
                .iter()
                .filter_map(|provider| provider.get("checkedAt")?.as_str())
                .max();
            self.since = latest.map(str::to_owned);
        }
        self.hide_success_later(cx);
        cx.notify();
    }

    fn pill(&self) -> Option<Pill> {
        rules::pill(
            providers(self.config.as_deref()),
            self.since.as_deref().unwrap_or_default(),
            &self.dismissed,
        )
    }

    fn hide_success_later(&mut self, cx: &mut Context<Self>) {
        let Some(pill) = self.pill().filter(|pill| pill.tone == Tone::Success) else {
            self.hide = None;
            return;
        };
        if self
            .hide
            .as_ref()
            .is_some_and(|(keys, _)| *keys == pill.dismiss)
        {
            return;
        }
        let keys = pill.dismiss.clone();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUCCESS_VISIBLE).await;
            let _ = this.update(cx, |this, cx| this.dismiss(keys, cx));
        });
        self.hide = Some((pill.dismiss, task));
    }

    fn dismiss(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        self.dismissed.extend(keys);
        cx.notify();
    }

    fn confirm(&self, candidates: Vec<Candidate>, window: &mut Window, cx: &mut Context<Self>) {
        let count = candidates.len();
        let amount = if count == 1 {
            strings::ONE_PROVIDER_UPDATE.to_owned()
        } else {
            strings::PROVIDER_UPDATES.replace("{count}", &count.to_string())
        };
        let names: Vec<&str> = candidates
            .iter()
            .map(|candidate| rules::name(&candidate.driver))
            .collect();
        let question = Question {
            title: strings::UPDATE_ONE_MACHINE.into(),
            description: format!("{amount}: {}", names.join(", ")).into(),
            confirm: strings::UPDATE.into(),
            destructive: false,
        };
        let view = cx.weak_entity();
        ask(window, cx, question, move |window, cx| {
            let handle = window.window_handle();
            let _ = view.update(cx, |this, cx| this.update_all(&candidates, handle, cx));
        });
    }

    fn update_all(
        &mut self,
        candidates: &[Candidate],
        handle: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        if self.waiting > 0 {
            return;
        }
        self.waiting = candidates.len();
        self.runs.clear();
        for candidate in candidates.iter().cloned() {
            let payload = json!({
                "provider": candidate.driver,
                "instanceId": candidate.instance_id,
            });
            crate::live::call(
                cx,
                "server.updateProvider",
                payload,
                move |this, answer, cx| {
                    let answer = answer.as_ref().map_err(reason);
                    this.runs.push(rules::outcome(&candidate, answer));
                    this.waiting = this.waiting.saturating_sub(1);
                    if this.waiting == 0 {
                        this.report(handle, cx);
                    }
                    cx.notify();
                },
            );
        }
        cx.notify();
    }

    fn report(&mut self, handle: AnyWindowHandle, cx: &mut Context<Self>) {
        let (ok, title, description) = rules::summary(&std::mem::take(&mut self.runs));
        let note = if ok {
            Notification::success(description)
        } else {
            Notification::error(description)
        }
        .title(title);
        let _ = handle.update(cx, |_, window, cx| window.push_notification(note, cx));
    }

    fn draw_pill(&self, pill: Pill, cx: &mut Context<Self>) -> AnyElement {
        let colors = Theme::installed(cx).colors;
        let (text, background) = match pill.tone {
            Tone::Loading | Tone::Success => {
                (colors.sidebar_foreground, colors.sidebar_control_surface)
            }
            Tone::Warning => (colors.warning, colors.warning.opacity(0.12)),
            Tone::Error => (colors.error, colors.error.opacity(0.12)),
        };
        let icon = match pill.tone {
            Tone::Loading => Spinner::new("provider-update-running").into_any_element(),
            Tone::Success => Icon::new(IconName::CircleCheck)
                .size_3p5()
                .into_any_element(),
            Tone::Error => Icon::new(IconName::TriangleAlert)
                .size_3p5()
                .into_any_element(),
            Tone::Warning => Icon::new(IconName::Download).size_3p5().into_any_element(),
        };
        let description: SharedString = pill.description.into();
        let dismiss = pill.dismiss;
        h_flex()
            .w_full()
            .min_h_7()
            .rounded_lg()
            .bg(background)
            .text_color(text)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .child(
                h_flex()
                    .id("provider-update-notice")
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .control(Role::Button, description.clone(), cx)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(description.clone())
                            .build(window, cx)
                    })
                    .on_click(|_, _, cx| crate::shell::navigate("/settings/providers", cx))
                    .child(icon)
                    .child(div().flex_1().min_w_0().child(pill.title)),
            )
            .when(!dismiss.is_empty(), |row| {
                row.child(
                    div().mr_1().child(
                        IconButton::new("dismiss-provider-update", IconName::X)
                            .label(strings::DISMISS)
                            .tooltip(strings::DISMISS)
                            .size(crate::ui::ButtonSize::IconXs)
                            .variant(crate::ui::ButtonVariant::Ghost)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.dismiss(dismiss.clone(), cx);
                            })),
                    ),
                )
            })
            .into_any_element()
    }

    /// `checkProviderUpdates`: the providers' versions are read again.
    fn check(&mut self, cx: &mut Context<Self>) {
        self.checking = true;
        crate::live::call(
            cx,
            "server.refreshProviders",
            json!({}),
            |this: &mut Self, _, cx| {
                this.checking = false;
                cx.notify();
            },
        );
        cx.notify();
    }

    fn draw_check(&self, cx: &mut Context<Self>) -> IconButton {
        let label = if self.checking {
            strings::CHECKING
        } else {
            strings::CHECK_FOR_UPDATES
        };
        IconButton::new("check-for-updates", IconName::RefreshCw)
            .label(label)
            .tooltip(label)
            .variant(crate::ui::ButtonVariant::GhostMuted)
            .size(crate::ui::ButtonSize::Icon)
            .disabled(self.checking || !self.can_manage)
            .on_click(cx.listener(|this, _, _, cx| this.check(cx)))
    }

    fn host_load_warning(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let message = self
            .config
            .as_deref()?
            .get("hostLoad")?
            .get("warning")?
            .get("message")?
            .as_str()?
            .to_owned();
        let colors = Theme::installed(cx).colors;
        Some(
            h_flex()
                .id("host-load-warning")
                .w_full()
                .min_h_7()
                .gap_2()
                .px_2()
                .py_1p5()
                .rounded_lg()
                .bg(colors.warning.opacity(0.12))
                .text_color(colors.warning)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .child(Icon::new(IconName::TriangleAlert).size_3p5())
                .child(div().flex_1().min_w_0().child(message))
                .into_any_element(),
        )
    }

    fn draw_app_update(&self, label: Label, cx: &mut Context<Self>) -> AnyElement {
        let colors = Theme::installed(cx).colors;
        let icon = if label.enabled {
            Icon::new(IconName::Download).size_3p5().into_any_element()
        } else {
            Spinner::new("app-update-running").into_any_element()
        };
        let row = h_flex()
            .id("app-update")
            .w_full()
            .min_h_7()
            .gap_2()
            .px_2()
            .rounded_lg()
            .bg(colors.sidebar_control_surface)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .child(icon)
            .child(label.text.clone());
        if !label.enabled {
            return row.into_any_element();
        }
        row.control(Role::Button, label.text, cx)
            .hover(move |row| row.bg(colors.sidebar_row_hover))
            .on_click(|_, _, cx| update_offer::click(cx))
            .into_any_element()
    }

    fn draw_offer(&self, candidates: Vec<Candidate>, cx: &mut Context<Self>) -> AnyElement {
        let colors = Theme::installed(cx).colors;
        let label = if candidates.len() == 1 {
            strings::UPDATE_ONE_PROVIDER.to_owned()
        } else {
            strings::UPDATE_PROVIDERS.replace("{count}", &candidates.len().to_string())
        };
        h_flex()
            .id("update-providers")
            .control(Role::Button, label.clone(), cx)
            .w_full()
            .min_h_7()
            .gap_2()
            .px_2()
            .rounded_lg()
            .bg(colors.sidebar_control_surface)
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .hover(move |row| row.bg(colors.sidebar_row_hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.confirm(candidates.clone(), window, cx);
            }))
            .child(Icon::new(IconName::Download).size_3p5())
            .child(label)
            .into_any_element()
    }
}

impl Render for Updates {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pill = self.pill();
        let running =
            self.waiting > 0 || pill.as_ref().is_some_and(|pill| pill.tone == Tone::Loading);
        let offered = if self.can_manage && !running {
            rules::candidates(providers(self.config.as_deref()))
        } else {
            Vec::new()
        };
        let app_update = update_offer::label(cx);
        v_flex()
            .px_2()
            .py_2()
            .gap_1()
            .children(app_update.map(|label| self.draw_app_update(label, cx)))
            .children(self.host_load_warning(cx))
            .children(pill.map(|pill| self.draw_pill(pill, cx)))
            .when(!offered.is_empty(), |column| {
                column.child(self.draw_offer(offered, cx))
            })
            .child(h_flex().justify_end().child(self.draw_check(cx)))
            .into_any_element()
    }
}
