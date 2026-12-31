//! The first recording's dialog when the server has no speech model (`VoiceInputSetup.tsx`):
//! download one, then start talking.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::component::{Icon, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::composer::state::{Composer, preference};
use super::{api, mic, order, strings as copy};
use crate::data::{DataError, SETTINGS_WRITE};
use crate::live;
use crate::screens::settings::connected::holds_scope;
use crate::screens::settings::voice::language_label;
use crate::theme::Theme;
use crate::ui::dialog::open_with_content;
use crate::ui::{Button, ButtonSize, ButtonVariant, Choice};

const POLL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub downloaded: Option<u64>,
    pub state: String,
    pub active: bool,
    pub recommended: bool,
    detects: bool,
    languages: Vec<String>,
}

impl Model {
    pub fn read(value: &Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        Some(Self {
            id: text("id")?,
            name: text("name")?,
            size: value["size"].as_f64().unwrap_or(0.0) as u64,
            downloaded: value["downloaded"].as_f64().map(|it| it as u64),
            state: text("state").unwrap_or_default(),
            active: value["active"] == true,
            recommended: value["recommended"] == true,
            detects: value["supportsLanguageDetection"] == true,
            languages: value["languages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|code| code.as_str().map(str::to_owned))
                .collect(),
        })
    }

    /// `effectiveSpeechLanguage`.
    fn speaks(&self, intent: &str) -> bool {
        match self.languages.as_slice() {
            [only] => only == intent,
            held => held.iter().any(|code| code == intent),
        }
    }
}

pub fn models(answer: &Value) -> Vec<Model> {
    let models = answer["models"].as_array().into_iter().flatten();
    models.filter_map(Model::read).collect()
}

/// `chooseSetupSpeechModel`: the model to offer and whether it is recommended for the language.
/// Without a chosen language only the server's own choice is offered.
pub fn choose(models: &[Model], selected: &str, intent: &str) -> Option<(Model, bool)> {
    let own = |model: &&Model| model.id == selected;
    if intent == "auto" {
        return models.iter().find(own).map(|model| (model.clone(), false));
    }
    let capable = || models.iter().filter(|model| model.speaks(intent));
    let model = capable()
        .find(own)
        .or_else(|| capable().find(|model| model.recommended || model.detects))
        .or_else(|| capable().next())?;
    Some((model.clone(), model.recommended))
}

pub struct Setup {
    composer: WeakEntity<Composer>,
    environment: String,
    selected: String,
    language: String,
    loading: bool,
    model: Option<(Model, bool)>,
    downloading: bool,
    catalog_failed: bool,
    error: Option<&'static str>,
    ready: bool,
    /// The connected microphones, listed once the model is ready.
    devices: Vec<order::Entry>,
    /// Counts downloads, so that a cancelled one changes nothing.
    attempt: u64,
}

/// Opens the dialog for `composer`'s recording on `environment`, whose chosen model is missing.
pub fn open(
    composer: WeakEntity<Composer>,
    environment: String,
    selected: String,
    window: &mut Window,
    cx: &mut App,
) {
    let language = preference(cx, "speechLanguage")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_owned();
    let body = cx.new(|cx| {
        let mut setup = Setup {
            composer,
            environment,
            selected,
            language,
            loading: false,
            model: None,
            downloading: false,
            catalog_failed: false,
            error: None,
            ready: false,
            devices: Vec::new(),
            attempt: 0,
        };
        setup.load(cx);
        setup
    });
    open_with_content(window, cx, move |dialog, _, cx| {
        let theme = Theme::installed(cx);
        dialog
            .w(px(480.))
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
        timeout: Option<Duration>,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<Value, DataError>, &mut Context<Self>) + 'static,
    ) {
        let environment = self.environment.clone();
        let attempt = self.attempt;
        live::run(
            cx,
            move |data| api::ask(data, environment, route, body, timeout),
            move |this: &mut Self, answer: Result<Value, DataError>, cx| {
                if this.attempt == attempt {
                    done(this, answer, cx);
                    cx.notify();
                }
            },
        );
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        self.ask(&["models"], None, None, cx, |this, answer, _| {
            this.loading = false;
            this.catalog_failed = answer.is_err();
            let found = answer.map(|answer| models(&answer)).unwrap_or_default();
            this.model = choose(&found, &this.selected, &this.language);
            if this.model.is_none() {
                this.error = Some(if this.catalog_failed {
                    copy::CATALOG_FAILED
                } else {
                    copy::NO_MODEL_FOR_LANGUAGE
                });
            }
        });
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        let Some((model, _)) = &self.model else {
            return;
        };
        let id = model.id.clone();
        self.attempt += 1;
        self.downloading = true;
        self.error = None;
        cx.notify();
        let body = json!({ "modelId": id });
        let timeout = Some(api::DOWNLOAD_TIMEOUT);
        self.ask(
            &["models", "download"],
            Some(body),
            timeout,
            cx,
            move |this, answer, cx| {
                let Ok(answer) = answer else {
                    return this.stop_with(copy::DOWNLOAD_FAILED);
                };
                let found = models(&answer).into_iter().find(|model| model.id == id);
                match found {
                    Some(model) if model.state == "installed" && answer["cancelled"] != true => {
                        if model.active {
                            this.confirm(cx);
                        } else {
                            this.select(id, cx);
                        }
                    }
                    _ => this.stop_with(copy::NOT_READY),
                }
            },
        );
        self.follow(cx);
    }

    fn select(&mut self, id: String, cx: &mut Context<Self>) {
        let body = json!({ "modelId": id });
        self.ask(
            &["models", "select"],
            Some(body),
            None,
            cx,
            |this, answer, cx| match answer {
                Ok(_) => this.confirm(cx),
                Err(_) => this.stop_with(copy::NOT_SELECTED),
            },
        );
    }

    /// The server's status says whether the model can be used now.
    fn confirm(&mut self, cx: &mut Context<Self>) {
        self.ask(
            &["status"],
            None,
            None,
            cx,
            |this, answer, _| match answer {
                Ok(status) if status["supported"] == true && status["state"] != "missing-model" => {
                    this.downloading = false;
                    this.ready = true;
                    this.devices = mic::list();
                }
                Ok(_) => this.stop_with(copy::NOT_READY),
                Err(_) => this.stop_with(copy::DOWNLOAD_FAILED),
            },
        );
    }

    fn stop_with(&mut self, error: &'static str) {
        self.downloading = false;
        self.error = Some(error);
    }

    /// Reads the progress every second while the download runs.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let attempt = self.attempt;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let goes_on = this.update(cx, |this, cx| {
                    if this.attempt != attempt || !this.downloading {
                        return false;
                    }
                    this.ask(&["models"], None, None, cx, |this, answer, _| {
                        let Some((held, _)) = &mut this.model else {
                            return;
                        };
                        let found = answer.map(|answer| models(&answer)).unwrap_or_default();
                        if let Some(model) = found.into_iter().find(|model| model.id == held.id) {
                            *held = model;
                        }
                    });
                    true
                });
                if !matches!(goes_on, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((model, _)) = &self.model else {
            return;
        };
        self.attempt += 1;
        self.downloading = false;
        let body = json!({ "modelId": model.id });
        self.ask(&["models", "cancel"], Some(body), None, cx, |_, _, _| {});
        window.close_dialog(cx);
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
        crate::shell::navigate("/settings/voice", cx);
    }

    fn progress(&self, model: &Model, cx: &App) -> Div {
        let colors = Theme::installed(cx).colors;
        let percent = model.downloaded.filter(|_| model.size > 0);
        let percent = percent.map(|done| (done * 100 / model.size).min(100));
        let words = if model.state == "verifying" {
            copy::VERIFYING.to_owned()
        } else {
            percent.map_or_else(
                || copy::STARTING_DOWNLOAD.to_owned(),
                |done| copy::PERCENT_DOWNLOADED.replace("{progress}", &done.to_string()),
            )
        };
        let done = percent.unwrap_or(0) as f32 / 100.0;
        v_flex()
            .gap_1p5()
            .child(
                div()
                    .h_1()
                    .rounded_full()
                    .bg(colors.muted)
                    .child(div().h_full().w(relative(done)).bg(colors.primary)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(words),
            )
    }

    fn model_card(&self, model: &Model, recommended: bool, cx: &App) -> Div {
        let theme = Theme::installed(cx);
        let muted = theme.colors.muted_foreground;
        let size = (model.size + 512 * 1024) / (1024 * 1024);
        let note = if recommended && self.language != "auto" {
            copy::RECOMMENDED_FOR.replace("{language}", &language_label(&self.language))
        } else {
            copy::INCLUDES_DETECTOR.to_owned()
        };
        v_flex()
            .gap_3()
            .p_3()
            .rounded(theme.sizes.radius_lg)
            .border_1()
            .border_color(theme.colors.border)
            .child(
                h_flex()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(model.name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(copy::MEGABYTES.replace("{size}", &size.to_string())),
                    ),
            )
            .child(div().text_xs().text_color(muted).child(note))
            .when(self.downloading, |card| {
                card.child(self.progress(model, cx))
            })
    }
}

impl Setup {
    /// Puts the picked microphone first in the saved order.
    fn microphone_choice(&self, cx: &mut Context<Self>) -> Choice {
        let held = live::Live::get(cx).map(|live| live.preferences().values().clone());
        let mut saved = order::read(&held.unwrap_or_default());
        order::remember(&mut saved, &self.devices);
        let chosen = order::preferred(&saved, &self.devices);
        let mut options = vec![(String::new(), copy::SYSTEM_DEFAULT.to_owned())];
        options.extend(self.devices.clone());
        Choice::new("voice-setup-microphone", chosen)
            .options(options)
            .width(440.)
            .on_pick(
                cx.listener(move |_, value: &SharedString, _: &mut Window, cx| {
                    let mut order = saved.clone();
                    if let Some(at) = order.iter().position(|(id, _)| id == value.as_ref()) {
                        let entry = order.remove(at);
                        order.insert(0, entry);
                    }
                    // A failed save still holds for this run.
                    let _ =
                        live::save_preferences(cx, &[("voiceMicrophones", order::value(&order))]);
                    cx.notify();
                }),
            )
    }
}

fn footer_button(id: &'static str, label: &'static str, variant: ButtonVariant) -> Button {
    Button::new(id)
        .label(label)
        .variant(variant)
        .size(ButtonSize::Sm)
}

impl Render for Setup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let muted = theme.colors.muted_foreground;
        let (title, description) = if self.ready {
            (copy::READY_TITLE, copy::READY_DESCRIPTION.to_owned())
        } else {
            let label = live::Live::get(cx).and_then(|live| {
                let held = live.environments();
                let found = held.into_iter().find(|it| it.id == self.environment);
                found.and_then(|it| it.label)
            });
            let description = label.map_or_else(
                || copy::SETUP_DESCRIPTION.to_owned(),
                |label| copy::SETUP_DESCRIPTION_ON.replace("{destination}", &label),
            );
            (copy::SETUP_TITLE, description)
        };
        let dialog = v_flex().p_4().gap_3().text_sm().child(
            v_flex()
                .pr_6()
                .gap_1()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_color(muted).child(description)),
        );
        if self.ready {
            let start = footer_button(
                "voice-setup-start",
                copy::START_DICTATING,
                ButtonVariant::Default,
            )
            .icon(IconName::Mic)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                window.close_dialog(cx);
                let composer = this.composer.clone();
                let _ = composer.update(cx, |composer, cx| composer.start_voice(cx));
            }));
            let settings = footer_button(
                "voice-setup-settings",
                copy::VOICE_SETTINGS,
                ButtonVariant::Ghost,
            )
            .on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.open_settings(window, cx)),
            );
            return dialog
                .child(
                    div()
                        // A microphone plugged in since is listed once the menu opens.
                        .capture_any_mouse_down(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            this.devices = mic::list();
                            cx.notify();
                        }))
                        .child(self.microphone_choice(cx)),
                )
                .child(h_flex().justify_between().child(settings).child(start));
        }
        let may = holds_scope(SETTINGS_WRITE, cx);
        let card = match &self.model {
            Some((model, recommended)) => Some(self.model_card(model, *recommended, cx)),
            None if self.loading => Some(div().text_color(muted).child(copy::LOADING_MODELS)),
            None => None,
        };
        let other = if self.model.is_some() {
            copy::OTHER_MODELS
        } else {
            copy::CHOOSE_MODEL
        };
        let mut actions = h_flex().gap_2();
        if self.catalog_failed && !self.loading {
            actions = actions.child(
                footer_button(
                    "voice-setup-retry",
                    copy::RETRY_MODELS,
                    ButtonVariant::Default,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load(cx))),
            );
        }
        if self.downloading {
            actions = actions.child(
                footer_button(
                    "voice-setup-cancel",
                    copy::CANCEL_DOWNLOAD,
                    ButtonVariant::Outline,
                )
                .disabled(!may)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.cancel(window, cx))),
            );
        }
        if self.model.is_some() {
            let label = if self.downloading {
                copy::DOWNLOADING
            } else if self.error.is_some() {
                copy::TRY_AGAIN
            } else if may {
                copy::DOWNLOAD_MODEL
            } else {
                copy::NEEDS_ADMIN
            };
            actions = actions.child(
                footer_button("voice-setup-download", label, ButtonVariant::Default)
                    .disabled(!may || self.downloading)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.download(cx))),
            );
        }
        dialog
            .children(card)
            .children(self.error.map(|error| {
                h_flex()
                    .items_start()
                    .gap_1p5()
                    .text_color(theme.colors.error_foreground)
                    .child(Icon::new(IconName::CircleAlert).size(px(14.)))
                    .child(div().flex_1().min_w_0().child(error))
            }))
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        footer_button("voice-setup-other", other, ButtonVariant::Ghost).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_settings(window, cx)
                            }),
                        ),
                    )
                    .child(actions),
            )
    }
}
