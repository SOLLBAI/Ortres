//! The dialog of a cloud destination (`CloudVoiceConfiguration.tsx`). The key is saved on the
//! environment; this device keeps only which provider it chose. Keys from a password manager
//! are set up in the web app.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::Icon;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::copy;
use crate::data::{DataError, PermissionStatus, SETTINGS_WRITE};
use crate::live::{self, Live};
use crate::screens::thread::voice::destination::{self, Destination, Provider};
use crate::screens::thread::voice::{DESTINATION, api};
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::input::input_state;
use crate::ui::{Button, ButtonSize, ButtonVariant, InputField};

struct Setup {
    environment: String,
    label: String,
    provider: Provider,
    /// This device already sends its sound there.
    active: bool,
    current_model: String,
    /// Whether each provider has a key; `None` until the environment said.
    saved: Option<bool>,
    key_failed: bool,
    /// OpenRouter's `(id, name)`.
    models: Option<Vec<(String, String)>>,
    models_failed: bool,
    model: String,
    key: Entity<InputState>,
    /// The words typed to find an OpenRouter model.
    search: Entity<InputState>,
    _searched: Subscription,
    remove: bool,
    busy: bool,
    error: bool,
    _typed: Subscription,
}

/// Opens the dialog for `provider` through `environment`.
pub fn open(environment: String, provider: Provider, window: &mut Window, cx: &mut App) {
    let label = destination::environments_with(cx, "cloudVoiceTranscription")
        .into_iter()
        .find(|(id, _)| *id == environment)
        .map_or_else(|| environment.clone(), |(_, label)| label);
    let (active, current_model) = match destination::chosen(cx) {
        Some(Destination::Cloud {
            environment: held,
            provider: chosen,
            model,
        }) if held == environment && chosen == provider => (true, model.unwrap_or_default()),
        _ => (false, String::new()),
    };
    let key = input_state(window, cx, copy::ENTER_KEY);
    key.update(cx, |state, cx| state.set_masked(true, window, cx));
    let search = input_state(window, cx, copy::SEARCH_TRANSCRIPTION_MODELS);
    let body = cx.new(|cx| {
        let typed = cx.subscribe_in(
            &key,
            window,
            |this: &mut Setup, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.submit(window, cx),
                InputEvent::Focus | InputEvent::Blur => {}
            },
        );
        let searched = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let mut setup = Setup {
            environment,
            label,
            provider,
            active,
            model: current_model.clone(),
            current_model,
            saved: None,
            key_failed: false,
            models: None,
            models_failed: false,
            key,
            remove: false,
            busy: false,
            error: false,
            _typed: typed,
            search,
            _searched: searched,
        };
        setup.load_key(cx);
        setup.load_models(cx);
        setup
    });
    open_with_content(window, cx, move |dialog, _, cx| {
        let theme = Theme::installed(cx);
        dialog
            .w(px(448.))
            .p_0()
            .rounded(theme.sizes.radius_2xl)
            .bg(theme.colors.popover)
            .close_button(true)
            .child(body.clone())
    });
}

impl Setup {
    fn ask(
        &self,
        route: &'static [&'static str],
        body: Option<Value>,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<Value, DataError>, &mut Context<Self>) + 'static,
    ) {
        let environment = self.environment.clone();
        let timeout = Some(Duration::from_secs(30));
        live::run(
            cx,
            move |data| api::ask(data, environment, route, body, timeout),
            move |this: &mut Self, answer: Result<Value, DataError>, cx| {
                done(this, answer, cx);
                cx.notify();
            },
        );
    }

    fn load_key(&mut self, cx: &mut Context<Self>) {
        self.key_failed = false;
        self.ask(
            &["cloud", "keys"],
            None,
            cx,
            |this, answer, _| match answer {
                Ok(keys) => this.saved = Some(keys[this.provider.name()] == true),
                Err(_) => this.key_failed = true,
            },
        );
    }

    /// The web's combobox: the models whose name or id has the typed words.
    fn model_picker(&self, models: &[(String, String)], cx: &mut Context<Self>) -> Div {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let query = self.search.read(cx).value().trim().to_lowercase();
        let mut list = div()
            .id("voice-cloud-models")
            .max_h(px(200.))
            .overflow_y_scroll()
            .p_1()
            .rounded(sizes.radius_lg)
            .border_1()
            .border_color(colors.border);
        let mut none = true;
        for (id, name) in models.iter().filter(|model| matches(model, &query)) {
            none = false;
            let picked = id.clone();
            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("voice-cloud-model-{id}")))
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(sizes.radius_md)
                    .text_sm()
                    .cursor_pointer()
                    .hover(move |row| row.bg(colors.accent))
                    .child(div().min_w_0().truncate().child(name.clone()))
                    .when(*id == self.model, |row| {
                        row.child(Icon::new(IconName::Check).size(px(14.)).flex_none())
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.model.clone_from(&picked);
                        cx.notify();
                    })),
            );
        }
        if none {
            let row = div().px_2().py_1().text_sm();
            list = list.child(
                row.text_color(colors.muted_foreground)
                    .child(copy::NO_CLOUD_MODELS_MATCH),
            );
        }
        let field = InputField::new("voice-cloud-model-search", self.search.clone())
            .aria_label(copy::OPENROUTER_MODEL);
        v_flex().gap_1().child(field).child(list)
    }

    fn load_models(&mut self, cx: &mut Context<Self>) {
        if self.provider != Provider::OpenRouter {
            return;
        }
        self.models_failed = false;
        let route = &["cloud", "openrouter", "models"];
        self.ask(route, None, cx, |this, answer, _| match answer {
            Ok(answer) => {
                let models = answer["models"].as_array().into_iter().flatten();
                let models = models.filter_map(|model| {
                    let text = |key: &str| model[key].as_str().map(str::to_owned);
                    Some((text("id")?, text("name")?))
                });
                this.models = Some(models.collect());
            }
            Err(_) => this.models_failed = true,
        });
    }

    fn can_manage(&self, cx: &App) -> bool {
        let data = Live::get(cx).and_then(Live::data);
        let status = data.and_then(|data| data.status(Some(&self.environment)).ok());
        match status.map(|status| status.permission) {
            Some(PermissionStatus::Granted(scopes)) => {
                scopes.iter().any(|held| held == SETTINGS_WRITE)
            }
            _ => true,
        }
    }

    fn grant(&self) -> Destination {
        Destination::Cloud {
            environment: self.environment.clone(),
            provider: self.provider,
            model: (self.provider == Provider::OpenRouter).then(|| self.model.clone()),
        }
    }

    /// From now on this device's recordings go there.
    fn enable(&mut self, cx: &mut Context<Self>) {
        let choice = [(DESTINATION, self.grant().value())];
        if live::save_preferences(cx, &choice).is_err() {
            self.error = true;
        }
    }

    /// The key in the field, if it can be one (`CloudSpeechApiKey`: printable ASCII that is not
    /// an address).
    fn typed_key(&self, cx: &App) -> (String, bool) {
        let typed = self.key.read(cx).value().trim().to_owned();
        let valid = !typed.is_empty()
            && typed.len() <= 4096
            && typed.chars().all(|c| c.is_ascii_graphic())
            && !typed.contains("://");
        (typed, valid)
    }

    /// Whether the form of the dialog can be sent.
    fn can_submit(&self, cx: &App) -> bool {
        let Some(saved) = self.saved.filter(|_| !self.busy && !self.remove) else {
            return false;
        };
        let may = self.can_manage(cx);
        let (typed, valid) = self.typed_key(cx);
        if self.provider != Provider::OpenRouter {
            return may && (self.active || !saved) && valid;
        }
        let listed = self.models.as_ref();
        let chosen = listed.is_some_and(|it| it.iter().any(|(id, _)| *id == self.model));
        let changed = self.model != self.current_model;
        let ready = if typed.is_empty() { saved } else { valid };
        chosen && ready && (!self.active || changed || valid) && (saved || may)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_submit(cx) {
            return;
        }
        let (key, _) = self.typed_key(cx);
        let routed = self.provider == Provider::OpenRouter;
        let grants = !self.active || (routed && self.model != self.current_model);
        if !key.is_empty() {
            return self.save_key(json!(key), grants, cx);
        }
        // A new model alone writes nothing to the environment.
        if grants {
            self.enable(cx);
        }
        window.close_dialog(cx);
    }

    /// Saves or removes the key on the environment, then closes.
    fn save_key(&mut self, key: Value, then_enable: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = false;
        cx.notify();
        let route: &'static [&'static str] = match self.provider {
            Provider::OpenAi => &["cloud", "openai", "key"],
            Provider::Xai => &["cloud", "xai", "key"],
            Provider::OpenRouter => &["cloud", "openrouter", "key"],
        };
        let window = cx.active_window();
        let body = json!({ "key": key });
        self.ask(route, Some(body), cx, move |this, answer, cx| {
            this.busy = false;
            if answer.is_err() {
                this.error = true;
                return;
            }
            if then_enable {
                this.enable(cx);
            }
            if let Some(window) = window {
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| window.close_dialog(cx));
                });
            }
        });
    }

    fn description(&self) -> String {
        let (name, label) = (self.provider.label(), self.label.as_str());
        let template = if self.remove {
            copy::REMOVE_KEY_DESCRIPTION
        } else if self.active && self.provider != Provider::OpenRouter {
            copy::KEY_SHARED_DESCRIPTION
        } else if self.provider == Provider::OpenRouter {
            copy::OPENROUTER_DISCLOSURE
        } else {
            copy::CLOUD_DISCLOSURE
        };
        template
            .replace("{name}", name)
            .replace("{environment}", label)
            .replace("{provider}", self.provider.company())
    }
}

fn footer_button(
    id: &'static str,
    label: impl Into<SharedString>,
    variant: ButtonVariant,
) -> Button {
    Button::new(id)
        .label(label)
        .variant(variant)
        .size(ButtonSize::Sm)
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Theme::installed(cx).colors;
        let muted = colors.muted_foreground;
        let routed = self.provider == Provider::OpenRouter;
        let may = self.can_manage(cx);
        let company = self.provider.company();
        let title = if self.remove {
            copy::REMOVE_KEY_TITLE.replace("{company}", company)
        } else if !self.active {
            copy::USE_TITLE.replace("{name}", self.provider.label())
        } else if routed {
            copy::MANAGE_OPENROUTER_TITLE.to_owned()
        } else {
            copy::MANAGE_KEY_TITLE.replace("{company}", company)
        };
        let saved = self.saved == Some(true);
        let editing = may && self.saved.is_some() && (routed || self.active || !saved);
        let (typed, valid) = self.typed_key(cx);
        let mut panel = v_flex().gap_2();
        if !self.remove {
            if self.key_failed && self.saved.is_none() {
                panel = panel.child(
                    footer_button("voice-key-retry", copy::RETRY_KEY, ButtonVariant::Outline)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load_key(cx))),
                );
            } else if self.saved.is_none() {
                panel = panel.child(div().text_color(muted).child(copy::CHECKING_KEY));
            } else {
                if routed {
                    panel = panel.child(div().child(copy::MODEL));
                    panel = match &self.models {
                        Some(models) => panel.child(self.model_picker(models, cx)),
                        None if self.models_failed => panel.child(
                            footer_button(
                                "voice-models-retry",
                                copy::RETRY_MODELS,
                                ButtonVariant::Outline,
                            )
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.load_models(cx)),
                            ),
                        ),
                        None => panel.child(div().text_color(muted).child(copy::LOADING_CLOUD)),
                    };
                }
                if editing {
                    let hint = if !typed.is_empty() && !valid {
                        copy::INVALID_KEY.to_owned()
                    } else if self.active && !routed {
                        copy::UPDATING_KEEPS.to_owned()
                    } else if routed && saved {
                        copy::LEAVE_BLANK.to_owned()
                    } else {
                        copy::CAN_BILL.replace("{environment}", &self.label)
                    };
                    let field = InputField::new("voice-cloud-key", self.key.clone())
                        .disabled(self.busy)
                        .aria_label(copy::API_KEY_OF.replace("{company}", company));
                    panel = panel
                        .child(div().child(if routed && saved {
                            copy::REPLACE_KEY
                        } else {
                            copy::API_KEY
                        }))
                        .child(field)
                        .child(div().text_color(muted).child(hint));
                } else if !saved {
                    let words = copy::ASK_ADMIN.replace("{environment}", &self.label);
                    panel = panel.child(div().child(words));
                } else if routed {
                    let words = copy::USES_SAVED_KEY.replace("{environment}", &self.label);
                    panel = panel.child(div().text_color(muted).child(words));
                } else {
                    panel = panel.child(div().text_color(muted).child(copy::ONLY_THIS_DEVICE));
                }
            }
        }

        let mut left = h_flex();
        if may && saved && (self.active || routed) && !self.remove {
            left = left.child(
                footer_button(
                    "voice-key-remove",
                    copy::REMOVE_KEY_MENU,
                    ButtonVariant::Ghost,
                )
                .disabled(self.busy)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.remove = true;
                    cx.notify();
                })),
            );
        }
        let mut actions = h_flex().gap_2().child(
            footer_button("voice-key-cancel", copy::CANCEL, ButtonVariant::Outline)
                .disabled(self.busy)
                .on_click(|_, window, cx| window.close_dialog(cx)),
        );
        if self.remove {
            actions = actions.child(
                footer_button(
                    "voice-key-delete",
                    copy::REMOVE_KEY,
                    ButtonVariant::Destructive,
                )
                .disabled(self.busy)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.save_key(Value::Null, false, cx);
                })),
            );
        } else if routed {
            if self.saved.is_some() && (saved || may) {
                let label = if self.active {
                    copy::SAVE
                } else {
                    copy::SAVE_AND_ENABLE
                };
                actions = actions.child(
                    footer_button("voice-key-save", label, ButtonVariant::Default)
                        .disabled(!self.can_submit(cx))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.submit(window, cx);
                        })),
                );
            }
        } else if editing {
            let label = if self.active {
                copy::SAVE_KEY
            } else {
                copy::SAVE_AND_ENABLE
            };
            actions = actions.child(
                footer_button("voice-key-save", label, ButtonVariant::Default)
                    .disabled(self.busy || !valid)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.submit(window, cx);
                    })),
            );
        } else if saved && !self.active {
            let label = copy::USE_PROVIDER.replace("{name}", self.provider.label());
            actions = actions.child(
                footer_button("voice-key-use", label, ButtonVariant::Default).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.enable(cx);
                        window.close_dialog(cx);
                    }),
                ),
            );
        }

        v_flex()
            .p_4()
            .gap_3()
            .text_sm()
            .child(
                v_flex()
                    .pr_6()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(div().text_color(muted).child(self.description())),
            )
            .child(panel)
            .children(self.error.then(|| {
                div()
                    .text_color(colors.destructive)
                    .child(copy::KEY_NOT_SAVED)
            }))
            .child(h_flex().justify_between().child(left).child(actions))
    }
}

/// Whether a model's name or id has the words, which are in lower case.
fn matches((id, name): &(String, String), query: &str) -> bool {
    name.to_lowercase().contains(query) || id.to_lowercase().contains(query)
}
