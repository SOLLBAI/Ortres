//! The Voice page, built from the shared settings controls.

use std::collections::HashMap;

use gpui_kit::component::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::connected::{Form, Notice, ready_config};
use super::super::fields::Page;
use super::super::model_choice::{ModelChoice, offered};
use super::browser;
use super::catalog::Catalog;
use super::cloud;
use super::mic_test::MicrophoneTest;
use super::{
    DEFAULT_MICROPHONE, LoadState, OnMutation, SpeechModel, VoiceModel, Word, copy, language_label,
};
use crate::screens::thread::voice::destination::{self, Destination, Provider};
use crate::theme::Theme;
use crate::ui::settings_target;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Choice, IconButton, InputField,
    InputSize, SettingsPageContainer, SettingsRow, SettingsSection, Switch,
};

const SEARCH: &str = "voice-model-search";
const SHARED: &str = "voice-words";
const PROJECT: &str = "voice-project-words";
const CUE: &str = "voice-correction";
const INSTRUCTIONS: &str = "voice-instructions";

fn save_cleanup_model(page: &mut VoiceScreen, selection: Value, cx: &mut Context<VoiceScreen>) {
    page.model.cleanup_separate_model = !selection.is_null();
    page.cleanup_selection = selection.clone();
    page.save(
        &json!({ "speechPostProcessingModelSelection": selection }),
        cx,
    );
    cx.notify();
}

impl Page for VoiceScreen {
    fn form(&mut self) -> &mut Form {
        &mut self.form
    }

    fn tell(&mut self, notice: Notice) {
        self.alert = Some(notice);
    }
}

pub struct VoiceScreen {
    theme: Theme,
    pub(super) model: VoiceModel,
    pub(super) on_mutation: OnMutation,
    pub(super) live: Option<Subscription>,
    pub(super) server_ready: bool,
    pub(super) alert: Option<Notice>,
    /// The cleanup model the server holds, so another device's pick is drawn.
    pub(super) cleanup_selection: Value,
    pub(super) catalog: Catalog,
    /// The order of the model list.
    model_sort: String,
    /// The connected microphones, as `(id, name)`.
    pub(super) devices: Vec<(String, String)>,
    test: Option<Entity<MicrophoneTest>>,
    form: Form,
    inputs: HashMap<&'static str, (Entity<InputState>, Subscription)>,
}

impl VoiceScreen {
    pub fn new(theme: Theme, model: VoiceModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            live: None,
            server_ready: true,
            alert: None,
            cleanup_selection: Value::Null,
            catalog: Catalog::default(),
            model_sort: "recommended".to_owned(),
            devices: Vec::new(),
            test: None,
            form: Form::default(),
            inputs: HashMap::new(),
        }
    }

    pub fn model(&self) -> &VoiceModel {
        &self.model
    }

    fn dispatch(&mut self, action: Value, cx: &mut Context<Self>) {
        self.change(cx, |model, on_mutation| model.mutate(action, on_mutation));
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
        let subscription = cx.subscribe_in(
            &input,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.commit(id, window, cx),
                InputEvent::Blur if id == CUE || id == INSTRUCTIONS => this.commit(id, window, cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            },
        );
        self.inputs.insert(id, (input.clone(), subscription));
        input
    }

    fn commit(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((input, _)) = self.inputs.get(id) else {
            return;
        };
        let input = input.clone();
        let text = input.read(cx).value().trim().to_owned();
        match id {
            SEARCH => {}
            CUE => {
                if text != self.model.correction_word {
                    self.dispatch(
                        json!({ "type": "setText", "key": "speechCorrectionWord", "value": text }),
                        cx,
                    );
                }
            }
            INSTRUCTIONS => {
                if text != self.model.cleanup_instructions {
                    self.dispatch(
                        json!({ "type": "setCleanupPrompt", "instructions": text }),
                        cx,
                    );
                }
            }
            _ => {
                self.dispatch(
                    json!({ "type": "addWords", "words": text, "project": id == PROJECT }),
                    cx,
                );
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
        }
    }

    fn on_action(
        &self,
        action: Value,
        cx: &mut Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
            this.dispatch(action.clone(), cx);
        })
    }

    fn button(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        action: Value,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id.into())
            .label(label)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(!self.model.can_mutate())
            .on_click(self.on_action(action, cx))
    }

    fn icon_button(
        &self,
        id: impl Into<SharedString>,
        icon: IconName,
        label: String,
        action: Value,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> IconButton {
        IconButton::new(id.into(), icon)
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Ghost)
            .label(label)
            .disabled(disabled || !self.model.can_mutate())
            .on_click(self.on_action(action, cx))
    }

    fn switch(
        &self,
        label: &'static str,
        checked: bool,
        key: &'static str,
        blocked: bool,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(format!("voice-{key}"))
            .checked(checked)
            .disabled(blocked || !self.model.can_mutate())
            .aria_label(label)
            .on_change(cx.listener(move |this, next: &bool, _: &mut Window, cx| {
                this.dispatch(json!({ "type": "setFlag", "key": key, "value": next }), cx);
            }))
    }

    fn choice(
        &self,
        label: &'static str,
        value: &str,
        options: Vec<(String, String)>,
        action: impl Fn(&str) -> Value + 'static,
        cx: &mut Context<Self>,
    ) -> Choice {
        Choice::new(
            SharedString::from(format!("voice-{label}")),
            value.to_owned(),
        )
        .options(options)
        .disabled(!self.model.can_mutate())
        .aria_label(label)
        .on_pick(
            cx.listener(move |this, value: &SharedString, _: &mut Window, cx| {
                this.dispatch(action(value.as_ref()), cx);
            }),
        )
    }

    fn text_choice(
        &self,
        label: &'static str,
        value: &str,
        options: &[(&str, &str)],
        key: &'static str,
        cx: &mut Context<Self>,
    ) -> Choice {
        let options = options
            .iter()
            .map(|(value, text)| ((*value).to_owned(), (*text).to_owned()))
            .collect();
        self.choice(
            label,
            value,
            options,
            move |value| json!({ "type": "setText", "key": key, "value": value }),
            cx,
        )
    }

    fn microphones_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let colors = &self.theme.colors;
        let last = self.model.microphone_order.len() - 1;
        let in_use = self.model.microphone_in_use();
        let mut list = div()
            .mt_3()
            .mb_2()
            .rounded(self.theme.sizes.radius_lg)
            .border_1()
            .border_color(colors.border)
            .flex()
            .flex_col();
        for (index, id) in self.model.microphone_order.iter().enumerate() {
            let mic = self.model.microphones.iter().find(|mic| &mic.id == id);
            let name = if id == DEFAULT_MICROPHONE {
                copy::SYSTEM_DEFAULT.to_owned()
            } else {
                mic.map(|mic| mic.label.clone())
                    .filter(|label| !label.is_empty())
                    .unwrap_or_else(|| copy::SAVED_MICROPHONE.to_owned())
            };
            let connected = id == DEFAULT_MICROPHONE || mic.is_some_and(|mic| mic.connected);
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .when(index > 0, |row| {
                        row.border_t_1().border_color(colors.border)
                    })
                    .child(
                        div()
                            .w_4()
                            .text_xs()
                            .text_color(colors.muted_foreground)
                            .child((index + 1).to_string()),
                    )
                    .child(div().flex_1().min_w_0().text_sm().child(name.clone()))
                    .when(in_use == Some(id.as_str()), |row| {
                        row.child(
                            Badge::new(format!("voice-mic-use-{index}"), copy::IN_USE)
                                .variant(BadgeVariant::Success),
                        )
                    })
                    .when(!connected, |row| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(colors.muted_foreground)
                                .child(copy::NOT_CONNECTED),
                        )
                    })
                    .child(self.icon_button(
                        format!("voice-mic-up-{index}"),
                        IconName::ArrowUp,
                        copy::MOVE_UP.replace("{name}", &name),
                        json!({ "type": "moveMicrophone", "index": index, "delta": -1 }),
                        index == 0,
                        cx,
                    ))
                    .child(self.icon_button(
                        format!("voice-mic-down-{index}"),
                        IconName::ArrowDown,
                        copy::MOVE_DOWN.replace("{name}", &name),
                        json!({ "type": "moveMicrophone", "index": index, "delta": 1 }),
                        index == last,
                        cx,
                    ))
                    .when(id != DEFAULT_MICROPHONE, |row| {
                        row.child(self.icon_button(
                            format!("voice-mic-forget-{index}"),
                            IconName::Close,
                            copy::FORGET.replace("{name}", &name),
                            json!({ "type": "forgetMicrophone", "id": id }),
                            false,
                            cx,
                        ))
                    }),
            );
        }
        let refresh = IconButton::new("voice-mic-refresh", gpui_kit::assets::IconName::RefreshCw)
            .label(copy::REFRESH_MICROPHONES)
            .tooltip(copy::REFRESH_MICROPHONES)
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Outline)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if this.live.is_some() {
                    this.refresh_microphones(cx);
                }
            }));
        SettingsRow::new("voice-microphone-row", copy::MICROPHONE)
            .description(copy::MICROPHONE_DESCRIPTION)
            .control(refresh)
            .child(list)
    }

    fn input_section(&mut self, cx: &mut Context<Self>) -> SettingsSection {
        let (_, hint) = VoiceModel::shortcut_mode_labels(&self.model.shortcut_mode);
        let modes: Vec<(&str, &str)> = ["auto", "hold", "toggle"]
            .iter()
            .map(|mode| (*mode, VoiceModel::shortcut_mode_labels(mode).0))
            .collect();
        let test = self
            .test
            .get_or_insert_with(|| cx.new(|_| MicrophoneTest::default()));
        let test = test.clone();
        SettingsSection::new("voice-input", copy::INPUT)
            .child(self.microphones_row(cx))
            .child(test)
            .child(
                SettingsRow::new("voice-shortcut-row", copy::DICTATION_SHORTCUT)
                    .description(format!("{hint}."))
                    .control(self.text_choice(
                        copy::DICTATION_SHORTCUT_MODE,
                        &self.model.shortcut_mode,
                        &modes,
                        "voiceShortcutMode",
                        cx,
                    )),
            )
    }

    fn destination_row(&self) -> SettingsRow {
        let label = match (
            self.model.destination.as_str(),
            self.model.cloud_provider.as_deref(),
        ) {
            ("off", _) => copy::OFF,
            ("cloud", Some("openai")) => copy::OPENAI,
            ("cloud", Some("xai")) => copy::GROK,
            ("cloud", Some("openrouter")) => copy::OPENROUTER,
            ("device", _) => copy::APPLE_SPEECH,
            _ => copy::CHOSEN_UNAVAILABLE,
        };
        SettingsRow::new("voice-destination-row", copy::TRANSCRIBE_WITH)
            .description(copy::TRANSCRIBE_DESCRIPTION)
            .control(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(label),
            )
    }

    /// Where speech goes: nowhere, an environment's own model, or a provider it forwards to.
    fn destination_choice(&self, cx: &mut Context<Self>) -> SettingsRow {
        let chosen = destination::chosen(cx).unwrap_or(Destination::Off);
        let mut destinations = vec![(Destination::Off, copy::OFF.to_owned())];
        for (id, label) in destination::environments_with(cx, "voiceTranscription") {
            destinations.push((Destination::Environment(id), label));
        }
        for (id, label) in destination::environments_with(cx, "cloudVoiceTranscription") {
            for provider in Provider::ALL {
                let words = copy::PROVIDER_VIA
                    .replace("{provider}", provider.label())
                    .replace("{environment}", &label);
                let cloud = Destination::Cloud {
                    environment: id.clone(),
                    provider,
                    model: None,
                };
                destinations.push((cloud, words));
            }
        }
        // A grant keeps its model; the list names only the provider and the environment.
        let is_chosen = |listed: &Destination| match (listed, &chosen) {
            (
                Destination::Cloud {
                    environment,
                    provider,
                    ..
                },
                Destination::Cloud {
                    environment: held,
                    provider: held_provider,
                    ..
                },
            ) => environment == held && provider == held_provider,
            _ => *listed == chosen,
        };
        let at = destinations.iter().position(|(it, _)| is_chosen(it));
        let at = at.unwrap_or_else(|| {
            destinations.push((chosen.clone(), copy::CHOSEN_UNAVAILABLE.to_owned()));
            destinations.len() - 1
        });
        let options: Vec<(String, String)> = destinations
            .iter()
            .enumerate()
            .map(|(index, (_, label))| (index.to_string(), label.clone()))
            .collect();
        let picked = destinations.clone();
        let choice = Choice::new("voice-destination", at.to_string())
            .options(options)
            .width(280.)
            .aria_label(copy::TRANSCRIBE_WITH)
            .on_pick(
                cx.listener(move |this, value: &SharedString, window: &mut Window, cx| {
                    let index = value.parse::<usize>().ok();
                    let Some((destination, _)) = index.and_then(|index| picked.get(index)) else {
                        return;
                    };
                    match destination {
                        // A provider is set up first; nothing is chosen until then.
                        Destination::Cloud {
                            environment,
                            provider,
                            ..
                        } => cloud::open(environment.clone(), *provider, window, cx),
                        other => this.choose_destination(other, cx),
                    }
                }),
            );
        let mut control = div().flex().items_center().gap_1p5().child(choice);
        if let Destination::Cloud {
            environment,
            provider,
            ..
        } = chosen
        {
            let words = if provider == Provider::OpenRouter {
                copy::MANAGE_OPENROUTER
            } else {
                copy::MANAGE_KEY
            };
            control = control.child(
                Button::new("voice-manage-key")
                    .label(words)
                    .size(ButtonSize::Sm)
                    .variant(ButtonVariant::Ghost)
                    .on_click(move |_, window, cx| {
                        cloud::open(environment.clone(), provider, window, cx);
                    }),
            );
        }
        SettingsRow::new("voice-destination-row", copy::TRANSCRIBE_WITH)
            .description(copy::TRANSCRIBE_DESCRIPTION)
            .control(control)
    }

    fn language_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let selected = self.model.selected_model();
        let description = match (self.model.destination.as_str(), selected) {
            ("device", _) => copy::DEVICE_LANGUAGE.to_owned(),
            ("cloud", _) => copy::PROVIDER_LANGUAGE.to_owned(),
            (_, Some(model)) if model.languages.len() > 1 => {
                copy::MODEL_DETECTS.replace("{model}", &model.name)
            }
            (_, Some(model)) => copy::MODEL_FIXED.replace("{model}", &model.name),
            (_, None) => copy::THIS_MODEL_FIXED.to_owned(),
        };
        let mut options = vec![("auto".to_owned(), copy::AUTO.to_owned())];
        options.extend(
            self.model
                .languages
                .iter()
                .map(|code| (code.clone(), language_label(code))),
        );
        SettingsRow::new("voice-language-row", copy::LANGUAGE)
            .description(description)
            .control(self.choice(
                copy::TRANSCRIPTION_LANGUAGE,
                &self.model.language,
                options,
                |value| json!({ "type": "setText", "key": "speechLanguage", "value": value }),
                cx,
            ))
    }

    fn model_card(&self, model: &SpeechModel, first: bool, cx: &mut Context<Self>) -> Div {
        let colors = &self.theme.colors;
        let badge = VoiceModel::model_badge_label(&model.badge);
        let downloading = matches!(model.state.as_str(), "downloading" | "verifying");
        let action = |kind: &str| json!({ "type": kind, "id": model.id });
        let mut badges = div().flex().flex_wrap().items_center().gap_1().child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(model.name.clone()),
        );
        if !badge.is_empty() {
            badges = badges.child(
                Badge::new(format!("voice-badge-{}", model.id), badge)
                    .variant(BadgeVariant::Secondary),
            );
        }
        if model.streaming {
            badges = badges.child(
                Badge::new(format!("voice-live-{}", model.id), copy::LIVE_PREVIEW)
                    .variant(BadgeVariant::Outline),
            );
        }
        let mut about = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(badges)
            .child(
                div()
                    .text_xs()
                    .text_color(colors.muted_foreground)
                    .child(VoiceModel::model_facts(model)),
            );
        if downloading {
            let done = VoiceModel::download_percent(model).min(100) as f32 / 100.0;
            about = about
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
                        .child(VoiceModel::download_progress_label(model)),
                );
        }
        let mut controls = div().flex().items_center().gap_1();
        controls = match model.state.as_str() {
            "selected" => controls.child(
                Button::new(SharedString::from(format!("voice-selected-{}", model.id)))
                    .label(copy::SELECTED)
                    .variant(ButtonVariant::Secondary)
                    .size(ButtonSize::Sm)
                    .disabled(true),
            ),
            "downloading" | "verifying" => controls.child(self.icon_button(
                format!("voice-cancel-{}", model.id),
                IconName::Close,
                copy::CANCEL_DOWNLOAD.replace("{name}", &model.name),
                action("cancelDownload"),
                false,
                cx,
            )),
            "downloaded" => controls
                .child(self.button(
                    format!("voice-use-{}", model.id),
                    copy::USE_MODEL,
                    action("selectModel"),
                    cx,
                ))
                .child(self.icon_button(
                    format!("voice-delete-{}", model.id),
                    IconName::Delete,
                    copy::DELETE_MODEL.replace("{name}", &model.name),
                    action("removeModel"),
                    false,
                    cx,
                )),
            _ => controls.child(self.button(
                format!("voice-download-{}", model.id),
                copy::DOWNLOAD,
                action("downloadModel"),
                cx,
            )),
        };
        div()
            .flex()
            .items_start()
            .gap_3()
            .p_3()
            .when(!first, |card| card.border_t_1().border_color(colors.border))
            .child(about)
            .child(controls)
    }

    fn models_row(&self, cx: &mut Context<Self>) -> SettingsRow {
        let colors = &self.theme.colors;
        let search = self.inputs.get(SEARCH).map(|(input, _)| input.clone());
        let query = search
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default();
        let found = browser::browse(&self.model.models, &query, &self.model_sort);
        // The one in use stays in the list when the search leaves it out.
        let in_use = self.model.models.iter().find(|it| it.state == "selected");
        let pinned = in_use.filter(|it| !found.contains(it));
        let mut list = div()
            .id("voice-models-list")
            .mt_2()
            .mb_2()
            .max_h(px(384.))
            .overflow_y_scroll()
            .rounded(self.theme.sizes.radius_lg)
            .border_1()
            .border_color(colors.border);
        if found.is_empty() {
            let none = div().px_3().py_3().text_sm();
            list = list.child(
                none.text_color(colors.muted_foreground)
                    .child(copy::NO_MODELS_MATCH),
            );
        }
        for (index, model) in pinned.into_iter().chain(found).enumerate() {
            list = list.child(self.model_card(model, index == 0, cx));
        }
        let sorts = browser::sorts();
        let label = sorts.iter().find(|(value, _)| *value == self.model_sort);
        let label = label.map_or("", |(_, label)| label.as_str());
        let sort = Choice::new("voice-model-sort", self.model_sort.clone())
            .aria_label(copy::SORT_AND_FILTER.replace("{sort}", label))
            .options(sorts.clone())
            .tall()
            .on_pick(
                cx.listener(|this, value: &SharedString, _: &mut Window, cx| {
                    this.model_sort = value.to_string();
                    cx.notify();
                }),
            );
        let field = search.map(|input| {
            div()
                .flex_1()
                .min_w_0()
                .child(InputField::new(SEARCH, input).aria_label(copy::SEARCH_TRANSCRIPTION_MODELS))
        });
        let tools = div().mt_3().flex().gap_2().children(field).child(sort);
        SettingsRow::new("voice-models-row", copy::MODELS)
            .child(tools)
            .child(list)
    }

    fn advanced_rows(&self, section: SettingsSection, cx: &mut Context<Self>) -> SettingsSection {
        let open = self.model.advanced_open;
        let toggle = Button::new("voice-advanced")
            .label(copy::ADVANCED)
            .icon(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Sm)
            .on_click(self.on_action(json!({ "type": "toggleAdvanced" }), cx));
        let section = section.child(div().flex().px_2().py_1().child(toggle));
        if !open {
            return section;
        }
        let streams = self
            .model
            .selected_model()
            .is_none_or(|model| model.streaming);
        let timeouts: Vec<(&str, &str)> = [
            "never",
            "immediately",
            "min_2",
            "min_5",
            "min_10",
            "min_15",
            "hour_1",
        ]
        .iter()
        .map(|timeout| (*timeout, VoiceModel::unload_label(timeout)))
        .collect();
        section
            .child(
                SettingsRow::new("voice-streaming-row", copy::STREAMING)
                    .description(if streams {
                        copy::STREAMING_DESCRIPTION
                    } else {
                        copy::NO_STREAMING
                    })
                    .control(self.switch(
                        copy::STREAMING,
                        self.model.streaming,
                        "speechStreaming",
                        !streams,
                        cx,
                    )),
            )
            .child(
                SettingsRow::new("voice-hardware-row", copy::HARDWARE)
                    .description(copy::HARDWARE_DESCRIPTION)
                    .control(self.text_choice(
                        copy::TRANSCRIPTION_HARDWARE,
                        &self.model.hardware,
                        &[("auto", copy::AUTO), ("cpu", copy::CPU)],
                        "speechAcceleration",
                        cx,
                    )),
            )
            .child(
                SettingsRow::new("voice-unload-row", copy::UNLOAD_MODEL)
                    .description(copy::UNLOAD_DESCRIPTION)
                    .control(self.text_choice(
                        copy::UNLOAD_MODEL,
                        &self.model.unload_timeout,
                        &timeouts,
                        "speechModelUnloadTimeout",
                        cx,
                    )),
            )
    }

    fn transcription_section(&self, cx: &mut Context<Self>) -> SettingsSection {
        let model = &self.model;
        let device = model.destination == "device";
        let openai = model.cloud_provider.as_deref() == Some("openai");
        let mut section = SettingsSection::new("voice-transcription", copy::TRANSCRIPTION);
        // Where speech is transcribed is a choice of the apps that can record.
        section = section.child(if self.live.is_none() {
            self.destination_row()
        } else {
            self.destination_choice(cx)
        });
        section = section.child(self.language_row(cx));
        if model
            .selected_model()
            .is_some_and(|model| model.translation)
        {
            section = section.child(
                SettingsRow::new("voice-translate-row", copy::TRANSLATE_TO_ENGLISH)
                    .description(copy::TRANSLATE_DESCRIPTION)
                    .control(self.switch(
                        copy::TRANSLATE_TO_ENGLISH,
                        model.translate_to_english,
                        "speechTranslateToEnglish",
                        false,
                        cx,
                    )),
            );
        }
        section = section
            .child(
                SettingsRow::new("voice-silence-row", copy::SILENCE_FILTERING)
                    .description(if device {
                        copy::APPLE_SILENCE
                    } else if openai {
                        copy::OPENAI_SILENCE
                    } else {
                        copy::SILENCE_DESCRIPTION
                    })
                    .control(self.switch(
                        copy::SILENCE_FILTERING,
                        model.silence_filtering,
                        "speechSilenceFiltering",
                        device || openai,
                        cx,
                    )),
            )
            .child(
                SettingsRow::new("voice-filler-row", copy::REMOVE_FILLER_WORDS)
                    .description(if device {
                        copy::APPLE_NO_FILLER
                    } else {
                        copy::FILLER_DESCRIPTION
                    })
                    .control(self.switch(
                        copy::REMOVE_FILLER_WORDS,
                        model.remove_filler_words,
                        "speechRemoveFillerWords",
                        device,
                        cx,
                    )),
            );
        if !model.models.is_empty() {
            section = section.child(self.models_row(cx));
            section = self.advanced_rows(section, cx);
        }
        section
    }

    fn dictionary_row(
        &mut self,
        id: &'static str,
        title: &'static str,
        description: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let input = self.input(id, copy::ADD_WORDS_PLACEHOLDER, String::new(), window, cx);
        let empty = input.read(cx).value().trim().is_empty();
        let project = id == PROJECT;
        let words: &[Word] = if project {
            &self.model.project_words
        } else {
            &self.model.shared_words
        };
        let add = Button::new(SharedString::from(format!("{id}-add")))
            .label(copy::ADD)
            .icon(IconName::Plus)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(empty || !self.model.can_mutate())
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.commit(id, window, cx);
            }));
        let mut chips = div().flex().flex_wrap().gap_1();
        for word in words {
            let mut chip = div()
                .flex()
                .items_center()
                .gap_1()
                .pl_2()
                .rounded(self.theme.sizes.radius_md)
                .border_1()
                .border_color(self.theme.colors.border)
                .text_xs()
                .child(word.term.clone());
            if !word.aliases.is_empty() {
                chip = chip.child(
                    div()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(format!("← {}", word.aliases.join(", "))),
                );
            }
            chips = chips.child(chip.child(self.icon_button(
                format!("{id}-remove-{}", word.term),
                IconName::Close,
                copy::REMOVE_WORD.replace("{term}", &word.term),
                json!({ "type": "removeWord", "term": word.term, "project": project }),
                false,
                cx,
            )));
        }
        SettingsRow::new(format!("{id}-row"), title)
            .description(description)
            .child(
                div()
                    .mt_3()
                    .mb_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    InputField::new(id, input)
                                        .size(InputSize::Compact)
                                        .disabled(!self.model.can_mutate())
                                        .aria_label(title),
                                ),
                            )
                            .child(add),
                    )
                    .child(chips),
            )
    }

    /// A cleanup model of its own, or the one that writes the other texts.
    fn cleanup_model_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsRow {
        let separate = self.model.cleanup_separate_model;
        let config = self.live.as_ref().and_then(|_| ready_config(cx));
        let seed = config.as_ref().and_then(|config| {
            let writer = &config["settings"]["textGenerationModelSelection"];
            if !writer.is_null() {
                return Some(writer.clone());
            }
            let (value, _) = offered(config, None, true).into_iter().next()?;
            let (instance, model) = value.split_once('\n')?;
            Some(json!({ "instanceId": instance, "model": model }))
        });
        let has_provider = config
            .as_ref()
            .is_some_and(|config| !offered(config, None, true).is_empty());
        let can_switch = separate || has_provider;
        let toggle = Switch::new("voice-cleanup-model")
            .checked(separate)
            .disabled(!can_switch || !self.model.can_mutate())
            .aria_label(copy::SEPARATE_CLEANUP_MODEL)
            .on_change(cx.listener(move |this, on: &bool, _: &mut Window, cx| {
                if !*on {
                    this.dispatch(json!({ "type": "useTextGenerationModel" }), cx);
                } else if let Some(seed) = seed.clone() {
                    save_cleanup_model(this, seed, cx);
                }
            }));
        let mut control = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2();
        if let Some(config) = config.as_ref().filter(|_| separate && has_provider) {
            let picker = ModelChoice {
                key: "speechPostProcessingModelSelection",
                label: copy::CLEANUP_MODEL,
                config,
                selection: Some(self.cleanup_selection.clone()).filter(|it| !it.is_null()),
                none: None,
                writes_text: true,
                is_locked: !self.model.can_mutate(),
                commit: save_cleanup_model,
            };
            control = control.child(picker.draw(self, window, cx));
        }
        let row = SettingsRow::new("voice-cleanup-model-row", copy::CLEANUP_MODEL)
            .description(copy::CLEANUP_MODEL_DESCRIPTION)
            .control(control.child(toggle));
        if separate && !has_provider {
            return row.status(copy::NO_PROVIDERS);
        }
        row
    }

    fn cleanup_section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> SettingsSection {
        let enabled = self.model.cleanup_enabled;
        let switch = Switch::new("voice-cleanup")
            .checked(enabled)
            .disabled(!self.model.can_mutate())
            .aria_label(copy::CLEAN_UP)
            .on_change(cx.listener(|this, next: &bool, _: &mut Window, cx| {
                this.dispatch(json!({ "type": "chooseCleanup", "value": next }), cx);
            }));
        let mut section = SettingsSection::new("voice-cleanup-section", copy::CLEANUP);
        section = section.child(
            SettingsRow::new("voice-cleanup-row", copy::CLEAN_UP)
                .description(copy::CLEAN_UP_DESCRIPTION)
                .control(switch),
        );
        if !enabled {
            return section;
        }
        let custom = self.model.cleanup_prompt_mode == "custom";
        let mut instructions = SettingsRow::new("voice-instructions-row", copy::INSTRUCTIONS)
            .description(if custom {
                copy::CUSTOM_INSTRUCTIONS
            } else {
                copy::BUILT_IN_DESCRIPTION
            })
            .control(self.choice(
                copy::CLEANUP_INSTRUCTIONS,
                &self.model.cleanup_prompt_mode,
                vec![
                    ("default".to_owned(), copy::BUILT_IN.to_owned()),
                    ("custom".to_owned(), copy::CUSTOM.to_owned()),
                ],
                |value| json!({ "type": "setCleanupPrompt", "mode": value }),
                cx,
            ));
        if custom {
            let value = self.model.cleanup_instructions.clone();
            let input = self.input(INSTRUCTIONS, "", value, window, cx);
            instructions = instructions.child(
                div().mt_3().mb_2().child(
                    InputField::new(INSTRUCTIONS, input)
                        .size(InputSize::Compact)
                        .disabled(!self.model.can_mutate())
                        .aria_label(copy::CUSTOM_CLEANUP_INSTRUCTIONS),
                ),
            );
        }
        section = section.child(instructions);
        let model_row = self.cleanup_model_row(window, cx);
        let value = self.model.correction_word.clone();
        let cue = self.input(CUE, copy::SORRY, value, window, cx);
        section.child(model_row).child(
            SettingsRow::new("voice-cue-row", copy::CORRECTION_CUE)
                .description(copy::CORRECTION_DESCRIPTION)
                .control(
                    div().w(rems(10.)).child(
                        InputField::new(CUE, cue)
                            .size(InputSize::Sm)
                            .disabled(!self.model.can_mutate())
                            .aria_label(copy::CORRECTION_CUE),
                    ),
                ),
        )
    }
}

impl Render for VoiceScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.model.advanced_open |=
            settings_target::wants(&["speech-streaming", "speech-hardware"], cx);
        let notice = match self.model.state {
            LoadState::Loading => Some(copy::LOADING),
            LoadState::Failed => Some(copy::ERROR),
            LoadState::Disconnected => Some(copy::CONNECT_ENV_FIRST),
            LoadState::NoPermission => Some(copy::DESKTOP_ONLY),
            LoadState::Ready => None,
        };
        let mut page = SettingsPageContainer::new("settings-voice-page");
        if let Some(alert) = &self.alert {
            page = page.child(alert.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.alert = None;
                cx.notify();
            })));
        }
        let page = match notice {
            Some(notice) => page.child(
                div()
                    .text_sm()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(notice),
            ),
            None => {
                let shared = self.dictionary_row(
                    SHARED,
                    copy::YOUR_DICTIONARY,
                    copy::YOUR_DICTIONARY_DESCRIPTION,
                    window,
                    cx,
                );
                let project = self.dictionary_row(
                    PROJECT,
                    copy::SHARED_DICTIONARY,
                    copy::SHARED_DESCRIPTION,
                    window,
                    cx,
                );
                let cleanup = self.cleanup_section(window, cx);
                // Before the transcription section, whose model list reads it.
                self.input(SEARCH, copy::SEARCH_MODELS, String::new(), window, cx);
                let mut dictionary =
                    SettingsSection::new("voice-dictionary", copy::DICTIONARY).child(shared);
                if self.server_ready {
                    dictionary = dictionary.child(project);
                }
                page.child(self.input_section(cx))
                    .child(self.transcription_section(cx))
                    .child(dictionary)
                    .child(cleanup)
            }
        };
        div()
            .id("settings-voice")
            .size_full()
            .overflow_y_scroll()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(page)
    }
}
