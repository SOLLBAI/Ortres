//! The Browser page, built from the shared settings controls.

use std::collections::HashMap;

use std::sync::Arc;

use gpui_kit::component::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::data::SETTINGS_WRITE;
use crate::live::commands::reason;
use crate::live::{self, Live};
use crate::screens::settings::connected::{
    Notice, ServerState, holds_scope, ready_config, update_settings,
};
use crate::screens::settings::outbox::Outbox;

use super::{
    BrowserModel, LoadState, OnMutation, VIEWPORT_PRESETS, Viewport, copy, is_search_url_template,
};
use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, IconButton, InputField,
    InputSize, SettingResetButton, SettingsPageContainer, SettingsRow, SettingsSection,
    SettingsUnavailableGroup, Switch,
};

const URL: &str = "browser-search-url";
const WIDTH: &str = "browser-viewport-width";
const HEIGHT: &str = "browser-viewport-height";

pub struct BrowserScreen {
    theme: Theme,
    model: BrowserModel,
    on_mutation: OnMutation,
    inputs: HashMap<&'static str, (Entity<InputState>, Subscription)>,
    /// Present in the running app, which reads the server; the pictures have none.
    server: Option<Server>,
    notice: Option<Notice>,
}

struct Server {
    outbox: Outbox<(String, Value)>,
    /// Whether this app may change the server's own setting.
    may_write_server: bool,
    _live: Subscription,
}

/// The one setting here that the server keeps; the others are this app's own preferences.
const AGENT_ACCESS: &str = "enableAgentBrowserAccess";

/// The page for the server's settings and this app's preferences.
pub(super) fn model_of(server: &Value, preferences: &Value) -> BrowserModel {
    let mut settings = server.as_object().cloned().unwrap_or_default();
    if let Some(preferences) = preferences.as_object() {
        settings.extend(
            preferences
                .iter()
                .filter(|(key, _)| *key != AGENT_ACCESS)
                .map(|(key, value)| (key.clone(), value.clone())),
        );
    }
    BrowserModel::from_fixture(&json!({ "settings": settings }))
}

impl BrowserScreen {
    pub fn new(theme: Theme, model: BrowserModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            inputs: HashMap::new(),
            server: None,
            notice: None,
        }
    }

    /// The page of the server this app is connected to, and of this app's own browser tab.
    pub fn connected(cx: &mut Context<Self>) -> Self {
        let outbox: Outbox<(String, Value)> = Outbox::default();
        let sink = outbox.clone();
        let mut screen = Self::new(
            Theme::installed(cx).clone(),
            BrowserModel::default(),
            Arc::new(move |changes| {
                for (key, value) in changes {
                    sink.push(((*key).to_owned(), value.clone()));
                }
            }),
        );
        screen.server = Some(Server {
            outbox,
            may_write_server: true,
            _live: cx.observe_global::<Live>(|this, cx| {
                this.sync(cx);
                cx.notify();
            }),
        });
        screen.sync(cx);
        screen
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(config) = ready_config(cx) else {
            return;
        };
        let advanced_open = self.model.advanced_open;
        let preferences = Live::get(cx).map(|live| live.preferences().values());
        self.model = model_of(&config["settings"], preferences.unwrap_or(&Value::Null));
        self.model.advanced_open = advanced_open;
        if let Some(server) = &mut self.server {
            server.may_write_server = holds_scope(SETTINGS_WRITE, cx);
        }
    }

    fn flush(&mut self, cx: &mut Context<Self>) {
        let Some(server) = &self.server else {
            return;
        };
        for (key, value) in server.outbox.take() {
            if key != AGENT_ACCESS {
                if let Err(error) = live::save_preferences(cx, &[(&key, value)]) {
                    self.notice = Some(Notice::error(copy::NOT_SAVED, error));
                }
                continue;
            }
            update_settings(cx, json!({ key: value }), |this: &mut Self, answer, cx| {
                if let Err(error) = answer {
                    this.notice = Some(Notice::error(copy::NOT_SAVED, reason(&error)));
                    this.sync(cx);
                    cx.notify();
                }
            });
        }
    }

    pub fn model(&self) -> &BrowserModel {
        &self.model
    }

    pub(super) fn patch(&mut self, changes: &[(&str, Value)], cx: &mut Context<Self>) {
        self.model.mutate(changes, &self.on_mutation);
        self.flush(cx);
        cx.notify();
    }

    /// Whether the setting cannot be changed here: read only, or the desktop app's to change.
    fn blocked(&self, key: &str) -> bool {
        let anywhere = matches!(
            key,
            "enableAgentBrowserAccess" | "browserSearchEngine" | "browserCustomSearchUrl"
        );
        let read_only = self
            .server
            .as_ref()
            .is_some_and(|server| key == AGENT_ACCESS && !server.may_write_server);
        read_only || !self.model.can_mutate() || !(self.model.desktop || anywhere)
    }

    fn input(
        &mut self,
        id: &'static str,
        placeholder: &'static str,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some((input, _)) = self.inputs.get(id) {
            return input.clone();
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(value)
        });
        let subscription = cx.subscribe(&input, move |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.commit(id, cx);
            }
        });
        self.inputs.insert(id, (input.clone(), subscription));
        input
    }

    fn commit(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let text = |id: &str| {
            self.inputs
                .get(id)
                .map(|(input, _)| input.read(cx).value().trim().to_owned())
        };
        if id == URL {
            if let Some(url) = text(URL)
                && url != self.model.custom_search_url
            {
                self.patch(&[("browserCustomSearchUrl", json!(url))], cx);
            }
            return;
        }
        let side = |id: &str| text(id).and_then(|side| side.parse().ok());
        let (Some(width), Some(height)) = (side(WIDTH), side(HEIGHT)) else {
            return;
        };
        if let Some(viewport) = Viewport::freeform(width, height)
            && self.model.viewport.size() != Some((width, height))
        {
            self.patch(&[("browserDefaultViewport", viewport.to_value())], cx);
        }
    }

    /// The row with a reset button while its value is not the default.
    fn resettable(
        &self,
        row: SettingsRow,
        id: &'static str,
        label: &'static str,
        is_default: bool,
        changes: Vec<(&'static str, Value)>,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        if is_default || changes.iter().any(|(key, _)| self.blocked(key)) {
            return row;
        }
        let listener = cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
            if changes
                .iter()
                .any(|(key, _)| *key == "browserCustomSearchUrl")
            {
                this.inputs.remove(URL);
            }
            this.inputs.remove(WIDTH);
            this.inputs.remove(HEIGHT);
            this.patch(&changes, cx);
        });
        row.reset_action(SettingResetButton::new(id, label).on_click(listener))
    }

    fn switch(
        &self,
        label: &'static str,
        checked: bool,
        key: &'static str,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(format!("browser-{key}"))
            .checked(checked)
            .disabled(self.blocked(key))
            .aria_label(label)
            .on_change(cx.listener(move |this, next: &bool, _: &mut Window, cx| {
                this.patch(&[(key, json!(next))], cx);
            }))
    }

    /// A menu whose picked value `change` turns into the stored one.
    fn choice(
        &self,
        label: &'static str,
        value: &str,
        options: Vec<(String, String)>,
        key: &'static str,
        change: impl Fn(&Self, &str) -> Option<Value> + 'static,
        cx: &mut Context<Self>,
    ) -> Choice {
        Choice::new(
            SharedString::from(format!("browser-{key}")),
            value.to_owned(),
        )
        .options(options)
        .disabled(self.blocked(key))
        .aria_label(label)
        .on_pick(
            cx.listener(move |this, value: &SharedString, _: &mut Window, cx| {
                if let Some(stored) = change(this, value.as_ref()) {
                    this.inputs.remove(WIDTH);
                    this.inputs.remove(HEIGHT);
                    this.patch(&[(key, stored)], cx);
                }
            }),
        )
    }

    fn profiles_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let colors = &self.theme.colors;
        let disabled = !self.model.desktop || !self.model.can_mutate();
        let mut list = div()
            .mt_2()
            .mb_2()
            .rounded(self.theme.sizes.radius_lg)
            .border_1()
            .border_color(colors.border)
            .flex()
            .flex_col();
        for (index, profile) in self.model.profiles.iter().enumerate() {
            let is_default = profile.id == self.model.default_profile_id;
            let id = profile.id.clone();
            let set_default = Button::new(SharedString::from(format!("browser-default-{id}")))
                .label(copy::SET_AS_DEFAULT)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .disabled(disabled)
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        this.patch(&[("browserDefaultProfileId", json!(id))], cx);
                    }),
                );
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .when(index > 0, |row| {
                        row.border_t_1().border_color(colors.border)
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_sm().child(profile.name.clone()))
                            .when(is_default, |name| {
                                name.child(
                                    Badge::new("browser-default-badge", copy::DEFAULT)
                                        .variant(BadgeVariant::Secondary),
                                )
                            }),
                    )
                    .when(!is_default, |row| row.child(set_default)),
            );
        }
        SettingsRow::new("browser-profiles-row", copy::BROWSER_PROFILES)
            .description(copy::PROFILES_DESCRIPTION)
            .child(list)
    }

    fn link_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let row = SettingsRow::new("browser-link-row", copy::OPEN_LINKS_IN)
            .description(copy::LINKS_DESCRIPTION)
            .control(self.choice(
                copy::OPEN_LINKS_IN,
                &self.model.link_target,
                options(&[("system", copy::YOUR_BROWSER), ("app", copy::ORTRES)]),
                "browserLinkTarget",
                |_, value| Some(json!(value)),
                cx,
            ));
        self.resettable(
            row,
            "browser-reset-link",
            copy::RESET_LINK_TARGET,
            self.model.link_target == "system",
            vec![("browserLinkTarget", json!("system"))],
            cx,
        )
    }

    fn preview_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let on = self.model.auto_show_floating_preview;
        let row = SettingsRow::new("browser-preview-row", copy::AUTO_SHOW_FLOATING_PREVIEW)
            .description(copy::PREVIEW_DESCRIPTION)
            .control(self.switch(
                copy::AUTO_SHOW_FLOATING_PREVIEW,
                on,
                "browserAutoShowFloatingPreview",
                cx,
            ));
        self.resettable(
            row,
            "browser-reset-preview",
            copy::RESET_AUTO_SHOW_FLOATING_PREVIEW,
            on,
            vec![("browserAutoShowFloatingPreview", json!(true))],
            cx,
        )
    }

    fn sleep_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let minutes = self.model.sleep_after_minutes;
        let row = SettingsRow::new("browser-sleep-row", copy::SLEEP_HIDDEN_TABS)
            .description(copy::SLEEP_DESCRIPTION)
            .control(self.choice(
                copy::SLEEP_HIDDEN_TABS,
                &minutes.to_string(),
                options(&[
                    ("5", copy::AFTER_5),
                    ("10", copy::AFTER_10),
                    ("30", copy::AFTER_30),
                    ("60", copy::AFTER_60),
                    ("0", copy::NEVER),
                ]),
                "browserSleepAfterMinutes",
                |_, value| value.parse::<u32>().ok().map(|minutes| json!(minutes)),
                cx,
            ));
        self.resettable(
            row,
            "browser-reset-sleep",
            copy::RESET_SLEEPING_TABS,
            minutes == 10,
            vec![("browserSleepAfterMinutes", json!(10))],
            cx,
        )
    }

    fn search_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<SettingsRow> {
        let engine = self.model.search_engine.clone();
        let url = self.model.custom_search_url.clone();
        let row = SettingsRow::new("browser-search-row", copy::SEARCH_ENGINE)
            .description(copy::SEARCH_DESCRIPTION)
            .control(self.choice(
                copy::SEARCH_ENGINE,
                &engine,
                options(&[
                    ("duckduckgo", "DuckDuckGo"),
                    ("google", "Google"),
                    ("bing", "Bing"),
                    ("brave", "Brave Search"),
                    ("kagi", "Kagi"),
                    ("ecosia", "Ecosia"),
                    ("custom", copy::CUSTOM),
                ]),
                "browserSearchEngine",
                |_, value| Some(json!(value)),
                cx,
            ));
        let mut rows = vec![self.resettable(
            row,
            "browser-reset-search",
            copy::RESET_SEARCH_ENGINE,
            engine == "duckduckgo" && url.is_empty(),
            vec![
                ("browserSearchEngine", json!("duckduckgo")),
                ("browserCustomSearchUrl", json!("")),
            ],
            cx,
        )];
        if engine == "custom" {
            let input = self.input(URL, copy::CUSTOM_URL_EXAMPLE, url.clone(), window, cx);
            let mut row = SettingsRow::new("browser-url-row", copy::CUSTOM_URL)
                .description(copy::CUSTOM_URL_DESCRIPTION)
                .control(
                    div().w(rems(16.)).child(
                        InputField::new(URL, input)
                            .size(InputSize::Sm)
                            .disabled(!self.model.can_mutate())
                            .aria_label(copy::CUSTOM_URL),
                    ),
                );
            if !is_search_url_template(&url) {
                row = row.status(copy::CUSTOM_URL_INVALID);
            }
            rows.push(row);
        }
        rows
    }

    fn viewport_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsRow {
        let viewport = self.model.viewport.clone();
        let mut menu = options(&[("fill", copy::FILL_PANEL), ("responsive", copy::RESPONSIVE)]);
        menu.extend(VIEWPORT_PRESETS.iter().map(|(id, name, width, height)| {
            ((*id).to_owned(), format!("{name} ({width} × {height})"))
        }));
        let mut controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2()
            .child(self.choice(
                copy::DEFAULT_VIEWPORT,
                viewport.selection(),
                menu,
                "browserDefaultViewport",
                |this, value| {
                    this.model
                        .viewport
                        .picked(value)
                        .map(|next| next.to_value())
                },
                cx,
            ));
        if let Some((width, height)) = viewport.size() {
            let enabled = !self.blocked("browserDefaultViewport");
            let mut field = |id, label: &'static str, side: u32, cx: &mut Context<Self>| {
                let input = self.input(id, "", side.to_string(), window, cx);
                div().w(rems(5.)).child(
                    InputField::new(id, input)
                        .size(InputSize::Sm)
                        .disabled(!enabled)
                        .aria_label(label),
                )
            };
            let width_field = field(WIDTH, copy::VIEWPORT_WIDTH, width, cx);
            let height_field = field(HEIGHT, copy::VIEWPORT_HEIGHT, height, cx);
            let rotate = IconButton::new("browser-rotate", IconName::RotateCw)
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Ghost)
                .label(if height >= width {
                    copy::ROTATE_LANDSCAPE
                } else {
                    copy::ROTATE_PORTRAIT
                })
                .disabled(!enabled)
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        if let Some(turned) = Viewport::freeform(height, width) {
                            this.inputs.remove(WIDTH);
                            this.inputs.remove(HEIGHT);
                            this.patch(&[("browserDefaultViewport", turned.to_value())], cx);
                        }
                    }),
                );
            controls = controls
                .child(width_field)
                .child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.muted_foreground)
                        .child("×"),
                )
                .child(height_field)
                .child(rotate);
        }
        let row = SettingsRow::new("browser-viewport-row", copy::DEFAULT_VIEWPORT)
            .description(copy::VIEWPORT_DESCRIPTION)
            .control(controls);
        self.resettable(
            row,
            "browser-reset-viewport",
            copy::RESET_VIEWPORT,
            viewport == Viewport::Fill,
            vec![("browserDefaultViewport", Viewport::Fill.to_value())],
            cx,
        )
    }

    fn zoom_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let zoom = self.model.default_zoom;
        let percent = |zoom: f32| (zoom * 100.0).round() as u32;
        let levels = [
            0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0,
            5.0_f32,
        ];
        let menu = levels
            .iter()
            .map(|level| (percent(*level).to_string(), format!("{}%", percent(*level))))
            .collect();
        let row = SettingsRow::new("browser-zoom-row", copy::DEFAULT_ZOOM)
            .description(copy::ZOOM_DESCRIPTION)
            .control(self.choice(
                copy::DEFAULT_ZOOM,
                &percent(zoom).to_string(),
                menu,
                "browserDefaultZoomFactor",
                |_, value| {
                    value
                        .parse::<u32>()
                        .ok()
                        .map(|percent| json!(f64::from(percent) / 100.0))
                },
                cx,
            ));
        self.resettable(
            row,
            "browser-reset-zoom",
            copy::RESET_ZOOM,
            percent(zoom) == 100,
            vec![("browserDefaultZoomFactor", json!(1.0))],
            cx,
        )
    }

    fn appearance_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let row = SettingsRow::new("browser-appearance-row", copy::DEFAULT_APPEARANCE)
            .description(copy::APPEARANCE_DESCRIPTION)
            .control(self.choice(
                copy::DEFAULT_APPEARANCE,
                &self.model.appearance,
                options(&[
                    ("system", copy::SYSTEM),
                    ("light", copy::LIGHT),
                    ("dark", copy::DARK),
                ]),
                "browserDefaultAppearance",
                |_, value| Some(json!(value)),
                cx,
            ));
        self.resettable(
            row,
            "browser-reset-appearance",
            copy::RESET_APPEARANCE,
            self.model.appearance == "system",
            vec![("browserDefaultAppearance", json!("system"))],
            cx,
        )
    }

    fn recording_rows(&self, cx: &mut Context<Self>) -> Vec<SettingsRow> {
        let rate = self.model.recording_frame_rate;
        let frame_rate = SettingsRow::new("browser-rate-row", copy::FRAME_RATE)
            .description(copy::FRAME_RATE_DESCRIPTION)
            .control(self.choice(
                copy::FRAME_RATE,
                &rate.to_string(),
                options(&[("30", "30 fps"), ("60", "60 fps")]),
                "browserRecordingFrameRate",
                |_, value| value.parse::<u32>().ok().map(|rate| json!(rate)),
                cx,
            ));
        let mut rows = vec![self.resettable(
            frame_rate,
            "browser-reset-rate",
            copy::RESET_FRAME_RATE,
            rate == 30,
            vec![("browserRecordingFrameRate", json!(30))],
            cx,
        )];
        for (id, title, description, checked, key) in [
            (
                "browser-keys-row",
                copy::KEY_PRESSES,
                copy::KEY_PRESSES_DESCRIPTION,
                self.model.recording_show_key_presses,
                "browserRecordingShowKeyPresses",
            ),
            (
                "browser-mouse-row",
                copy::MOUSE_PRESSES,
                copy::MOUSE_PRESSES_DESCRIPTION,
                self.model.recording_show_mouse_presses,
                "browserRecordingShowMousePresses",
            ),
        ] {
            rows.push(
                SettingsRow::new(id, title)
                    .description(description)
                    .control(self.switch(title, checked, key, cx)),
            );
        }
        rows
    }

    /// Adds rows the web client cannot change, under the note that says so.
    fn desktop_rows(
        &self,
        section: SettingsSection,
        id: &'static str,
        rows: Vec<SettingsRow>,
    ) -> SettingsSection {
        if self.model.desktop {
            return rows.into_iter().fold(section, SettingsSection::child);
        }
        let group = SettingsUnavailableGroup::new(id, copy::DESKTOP_ONLY);
        section.child(
            rows.into_iter()
                .fold(group, SettingsUnavailableGroup::child),
        )
    }

    fn browsing_section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsSection {
        let mut rows = vec![self.profiles_row(cx), self.link_row(cx)];
        // The running app has no floating preview and cannot put a page to sleep.
        if self.server.is_none() {
            rows.extend([self.preview_row(cx), self.sleep_row(cx)]);
        }
        let mut section = self.desktop_rows(
            SettingsSection::new("browser-browsing", copy::BROWSING),
            "browser-browsing-desktop",
            rows,
        );
        for row in self.search_rows(window, cx) {
            section = section.child(row);
        }
        let open = self.model.advanced_open;
        let toggle = Button::new("browser-advanced")
            .label(copy::ADVANCED)
            .icon(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|this, _: &ClickEvent, _: &mut Window, cx| {
                this.model.advanced_open = !this.model.advanced_open;
                cx.notify();
            }));
        section = section.child(div().flex().px_2().py_1().child(toggle));
        if !open {
            return section;
        }
        let rows = vec![
            self.viewport_row(window, cx),
            self.zoom_row(cx),
            self.appearance_row(cx),
        ];
        self.desktop_rows(section, "browser-advanced-desktop", rows)
    }
}

fn options(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect()
}

impl Render for BrowserScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.server.is_some() {
            self.theme = Theme::installed(cx).clone();
        }
        let blocked = ServerState::read(cx)
            .notice()
            .filter(|_| self.server.is_some());
        let notice = match self.model.state {
            LoadState::Loading => Some(copy::LOADING),
            LoadState::Failed => Some(copy::ERROR),
            LoadState::Disconnected => Some(copy::DISCONNECTED),
            LoadState::NoPermission => Some(copy::DESKTOP_ONLY),
            LoadState::Ready => None,
        };
        let page = SettingsPageContainer::new("settings-browser-page");
        let mut page = match notice {
            _ if blocked.is_some() => match blocked {
                Some(blocked) => page.child(blocked),
                None => page,
            },
            Some(notice) => page.child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(notice),
            ),
            None => {
                let on = self.model.agent_browser_access;
                let agent = SettingsRow::new("browser-agent-row", copy::AGENT_BROWSER_ACCESS)
                    .description(copy::AGENT_BROWSER_ACCESS_DESCRIPTION)
                    .control(self.switch(
                        copy::AGENT_BROWSER_ACCESS,
                        on,
                        "enableAgentBrowserAccess",
                        cx,
                    ));
                let agent = self.resettable(
                    agent,
                    "browser-reset-agent",
                    copy::RESET_AGENT_BROWSER_ACCESS,
                    on,
                    vec![("enableAgentBrowserAccess", json!(true))],
                    cx,
                );
                let browsing = self.browsing_section(window, cx);
                // The running app cannot record a page.
                let recordings = self.server.is_none().then(|| {
                    let rows = self.recording_rows(cx);
                    self.desktop_rows(
                        SettingsSection::new("browser-recordings", copy::RECORDINGS),
                        "browser-recordings-desktop",
                        rows,
                    )
                });
                let page = page
                    .child(
                        SettingsSection::new("browser-agent-access", copy::AGENT_ACCESS)
                            .child(agent),
                    )
                    .child(browsing);
                match recordings {
                    Some(recordings) => page.child(recordings),
                    None => page,
                }
            }
        };
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        div()
            .id("settings-browser")
            .size_full()
            .overflow_y_scroll()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(page)
    }
}
