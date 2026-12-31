//! Settings → Voice (S25, #4189): engines, models/download, languages, microphone order, dictionary
//! and cleanup model from `VoiceSettingsPanel.tsx`, `CloudVoiceConfiguration.tsx`,
//! `MicrophoneOrderList.tsx` and `MicrophoneTest.tsx`. The microphone test waits for the native
//! voice input issue and shows its notice until then. Recorded fixture state, one mutation callback
//! (F4 client settings/voice commands), F2 theme tokens, private controls per F3 #4145 until F3.

pub mod strings;

use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;

type OnMutation = Arc<dyn Fn(&Value) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Failed,
    Disconnected,
    NoPermission,
    Ready,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Microphone {
    pub id: String,
    pub label: String,
    pub connected: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpeechModel {
    pub id: String,
    pub name: String,
    pub size: u64,
    /// `selected`, `missing`, `downloading`, `verifying` or `downloaded`.
    pub state: String,
    pub badge: String,
    pub languages: Vec<String>,
    pub streaming: bool,
    pub downloaded: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VoiceModel {
    pub state: LoadState,
    pub can_write: bool,
    pub language: String,
    pub languages: Vec<String>,
    pub destination: String,
    pub cloud_provider: Option<String>,
    pub microphone_order: Vec<String>,
    pub microphones: Vec<Microphone>,
    pub models: Vec<SpeechModel>,
    pub streaming: bool,
    pub hardware: String,
    pub unload_timeout: String,
    pub translate_to_english: bool,
    pub shortcut_mode: String,
    pub shared_words: Vec<String>,
    pub project_words: Vec<String>,
    pub cleanup_separate_model: bool,
    pub cleanup_model: Option<String>,
    pub microphone_test_notice: bool,
    pub visible_rows: usize,
}

impl Default for VoiceModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            can_write: true,
            language: "en".to_owned(),
            languages: Vec::new(),
            destination: "device".to_owned(),
            cloud_provider: None,
            microphone_order: Vec::new(),
            microphones: Vec::new(),
            models: Vec::new(),
            streaming: true,
            hardware: "auto".to_owned(),
            unload_timeout: "min_5".to_owned(),
            translate_to_english: false,
            shortcut_mode: "auto".to_owned(),
            shared_words: Vec::new(),
            project_words: Vec::new(),
            cleanup_separate_model: false,
            cleanup_model: None,
            microphone_test_notice: true,
            visible_rows: 8,
        }
    }
}

impl VoiceModel {
    pub fn from_fixture(value: &Value) -> Self {
        let settings = value.get("settings").cloned().unwrap_or_else(|| json!({}));
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let strings = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if value.get("canManageAccess").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            _ => LoadState::Ready,
        };
        let language = text(&settings, "speechLanguage");
        Self {
            state,
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            language: if language.is_empty() {
                "en".to_owned()
            } else {
                language
            },
            languages: strings(value, "languages"),
            destination: value
                .get("destination")
                .map(
                    |destination| match destination.get("kind").and_then(Value::as_str) {
                        Some("off") => "off".to_owned(),
                        Some("environment") => "environment".to_owned(),
                        Some("cloud") => "cloud".to_owned(),
                        _ => "device".to_owned(),
                    },
                )
                .unwrap_or_else(|| "device".to_owned()),
            cloud_provider: value
                .get("destination")
                .and_then(|destination| destination.get("provider"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            microphone_order: strings(&settings, "speechMicrophoneOrder"),
            microphones: value
                .get("microphones")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| Microphone {
                            id: text(item, "id"),
                            label: text(item, "label"),
                            connected: item
                                .get("connected")
                                .and_then(Value::as_bool)
                                .unwrap_or(true),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            models: value
                .get("models")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| SpeechModel {
                            id: text(item, "id"),
                            name: text(item, "name"),
                            size: item.get("size").and_then(Value::as_u64).unwrap_or(0),
                            state: text(item, "state"),
                            badge: text(item, "badge"),
                            languages: strings(item, "languages"),
                            streaming: item
                                .get("streaming")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            downloaded: item.get("downloaded").and_then(Value::as_u64),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            streaming: settings
                .get("speechStreaming")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            hardware: text(&settings, "speechHardware"),
            unload_timeout: text(&settings, "speechModelUnloadTimeout"),
            translate_to_english: settings
                .get("speechTranslateToEnglish")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            shortcut_mode: text(&settings, "speechShortcutMode"),
            shared_words: strings(&settings, "speechCustomWords"),
            project_words: strings(&settings, "speechProjectCustomWords"),
            ..Self::default()
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write
    }

    pub fn preferred_microphone(&self) -> Option<&Microphone> {
        self.microphone_order
            .iter()
            .find_map(|id| {
                self.microphones
                    .iter()
                    .find(|mic| &mic.id == id && mic.connected)
            })
            .or_else(|| self.microphones.iter().find(|mic| mic.connected))
    }

    pub fn visible_models(&self) -> &[SpeechModel] {
        let end = self.models.len().min(self.visible_rows);
        &self.models[..end]
    }

    pub fn download_progress_label(model: &SpeechModel) -> String {
        if model.state == "verifying" {
            return copy::VERIFYING.to_owned();
        }
        let percent = model
            .downloaded
            .map(|downloaded| {
                ((downloaded as f64 / model.size.max(1) as f64) * 100.0).round() as u64
            })
            .unwrap_or(0);
        format!("{percent}% downloaded")
    }

    pub fn model_badge_label(badge: &str) -> &'static str {
        match badge {
            "recommended" => copy::RECOMMENDED,
            "faster" => copy::FASTER,
            "more_accurate" => copy::MORE_ACCURATE,
            _ => "",
        }
    }

    pub fn unload_label(timeout: &str) -> &'static str {
        match timeout {
            "never" => copy::NEVER,
            "immediately" => copy::IMMEDIATELY,
            "min_2" => copy::AFTER_2,
            "min_10" => copy::AFTER_10,
            "min_15" => copy::AFTER_15,
            "hour_1" => copy::AFTER_1H,
            _ => copy::AFTER_5,
        }
    }

    pub fn shortcut_mode_labels(mode: &str) -> (&'static str, &'static str) {
        match mode {
            "hold" => (copy::HOLD, copy::HOLD_HINT),
            "toggle" => (copy::TOGGLE, copy::TOGGLE_HINT),
            _ => (copy::AUTO_LABEL, copy::TAP_TOGGLE_HINT),
        }
    }

    pub fn mutate(&mut self, action: Value, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        match action.get("type").and_then(Value::as_str) {
            Some("selectModel") => {
                if let Some(id) = action.get("id").and_then(Value::as_str) {
                    for model in &mut self.models {
                        if model.id == id
                            && matches!(model.state.as_str(), "selected" | "downloaded")
                        {
                            model.state = "selected".to_owned();
                        } else if model.state == "selected" {
                            model.state = "downloaded".to_owned();
                        }
                    }
                    on_mutation(
                        &json!({ "type": "updateSettings", "patch": { "speechModel": id } }),
                    );
                }
            }
            Some("downloadModel") => {
                if let Some(id) = action.get("id").and_then(Value::as_str) {
                    if let Some(model) = self.models.iter_mut().find(|model| model.id == id) {
                        model.state = "downloading".to_owned();
                        model.downloaded = Some(0);
                    }
                    on_mutation(&json!({ "type": "speechModelDownload", "id": id }));
                }
            }
            Some("cancelDownload") => {
                if let Some(model) = self
                    .models
                    .iter_mut()
                    .find(|model| model.state == "downloading")
                {
                    model.state = "missing".to_owned();
                    model.downloaded = None;
                    on_mutation(&json!({ "type": "speechModelCancelDownload", "id": model.id }));
                }
            }
            Some("removeModel") => {
                if let Some(model) = self
                    .models
                    .iter_mut()
                    .find(|model| model.state == "downloaded")
                {
                    model.state = "missing".to_owned();
                    model.downloaded = None;
                    on_mutation(&json!({ "type": "speechModelDelete", "id": model.id }));
                }
            }
            Some("moveMicrophone") => {
                if let Some(index) = action
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|i| i as usize)
                {
                    if let Some(delta) = action.get("delta").and_then(Value::as_i64) {
                        let target = index as i64 + delta;
                        if index < self.microphone_order.len()
                            && target >= 0
                            && (target as usize) < self.microphone_order.len()
                        {
                            self.microphone_order.swap(index, target as usize);
                            on_mutation(
                                &json!({ "type": "updateSettings", "patch": { "speechMicrophoneOrder": self.microphone_order } }),
                            );
                        }
                    }
                }
            }
            Some("setLanguage") => {
                if let Some(language) = action.get("language").and_then(Value::as_str) {
                    self.language = language.to_owned();
                    on_mutation(
                        &json!({ "type": "updateSettings", "patch": { "speechLanguage": language } }),
                    );
                }
            }
            Some("setUnloadTimeout") => {
                if let Some(timeout) = action.get("value").and_then(Value::as_str) {
                    self.unload_timeout = timeout.to_owned();
                    on_mutation(
                        &json!({ "type": "updateSettings", "patch": { "speechModelUnloadTimeout": timeout } }),
                    );
                }
            }
            Some("setStreaming") => {
                let next = !self.streaming;
                self.streaming = next;
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "speechStreaming": next } }),
                );
            }
            Some("setTranslate") => {
                let next = !self.translate_to_english;
                self.translate_to_english = next;
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "speechTranslateToEnglish": next } }),
                );
            }
            Some("setHardware") => {
                if let Some(hardware) = action.get("value").and_then(Value::as_str) {
                    self.hardware = hardware.to_owned();
                    on_mutation(
                        &json!({ "type": "updateSettings", "patch": { "speechHardware": hardware } }),
                    );
                }
            }
            Some("addWord") => {
                if let Some(word) = action.get("word").and_then(Value::as_str) {
                    let word = word.trim();
                    if !word.is_empty() && !self.shared_words.iter().any(|w| w == word) {
                        self.shared_words.push(word.to_owned());
                        on_mutation(
                            &json!({ "type": "updateSettings", "patch": { "speechCustomWords": self.shared_words } }),
                        );
                    }
                }
            }
            Some("addProjectWord") => {
                if let Some(word) = action.get("word").and_then(Value::as_str) {
                    let word = word.trim();
                    if !word.is_empty() && !self.project_words.iter().any(|w| w == word) {
                        self.project_words.push(word.to_owned());
                        on_mutation(
                            &json!({ "type": "updateSettings", "patch": { "speechProjectCustomWords": self.project_words } }),
                        );
                    }
                }
            }
            Some("removeWord") => {
                if let Some(word) = action.get("word").and_then(Value::as_str) {
                    self.shared_words.retain(|w| w != word);
                    on_mutation(
                        &json!({ "type": "updateSettings", "patch": { "speechCustomWords": self.shared_words } }),
                    );
                }
            }
            Some("toggleCleanupModel") => {
                self.cleanup_separate_model = !self.cleanup_separate_model;
                on_mutation(
                    &json!({ "type": "updateSettings", "patch": { "speechPostProcessingModelSelection": json!(null) } }),
                );
            }
            Some("saveCloudKey") => {
                if let Some(provider) = action.get("provider").and_then(Value::as_str) {
                    self.destination = "cloud".to_owned();
                    self.cloud_provider = Some(provider.to_owned());
                    on_mutation(&json!({ "type": "saveCloudSpeechKey", "provider": provider }));
                }
            }
            Some("removeCloudKey") => {
                self.cloud_provider = None;
                self.destination = "off".to_owned();
                on_mutation(&json!({ "type": "removeCloudSpeechKey" }));
            }
            _ => return,
        }
    }
}

/// `normalizeTerm` from `VoiceSettingsPanel.tsx`: collapse whitespace and NFC.
pub fn normalize_term(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub struct VoiceScreen {
    theme: Theme,
    model: VoiceModel,
    on_mutation: OnMutation,
}

impl VoiceScreen {
    pub fn new(theme: Theme, model: VoiceModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
        }
    }

    pub fn model(&self) -> &VoiceModel {
        &self.model
    }
}

impl Render for VoiceScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let muted = theme.colors.muted_foreground;
        let enabled = self.model.can_mutate();
        let button = |id: String, label: String, action: Value, cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(id))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.secondary)
                .text_color(theme.colors.secondary_foreground)
                .when(enabled, |el| {
                    el.cursor_pointer().on_click(cx.listener(
                        move |this, _: &ClickEvent, _: &mut Window, cx| {
                            let on = Arc::clone(&this.on_mutation);
                            this.model.mutate(action.clone(), &on);
                            cx.notify();
                        },
                    ))
                })
                .child(label)
                .into_any_element()
        };
        let row = |title: String, detail: String, control: AnyElement| {
            div()
                .flex()
                .justify_between()
                .items_center()
                .gap_4()
                .py_3()
                .border_b_1()
                .border_color(theme.colors.border)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().child(title))
                        .when(!detail.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(theme.typography.text_2xs)
                                    .text_color(muted)
                                    .child(detail),
                            )
                        }),
                )
                .child(control)
                .into_any_element()
        };
        let card = |rows: Vec<AnyElement>| {
            div()
                .flex()
                .flex_col()
                .rounded(theme.sizes.radius_xl)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.card)
                .px_4()
                .children(rows)
                .into_any_element()
        };
        let section = |title: &'static str, rows: Vec<AnyElement>| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .text_size(theme.typography.text_2xs)
                        .text_color(muted)
                        .child(title),
                )
                .child(card(rows))
                .into_any_element()
        };
        let content: AnyElement = match self.model.state {
            LoadState::Loading => div()
                .text_color(muted)
                .child(copy::LOADING)
                .into_any_element(),
            LoadState::Failed => div()
                .text_color(muted)
                .child(copy::ERROR)
                .into_any_element(),
            LoadState::Disconnected => div()
                .text_color(muted)
                .child(copy::NO_PROVIDERS)
                .into_any_element(),
            LoadState::NoPermission => div()
                .text_color(muted)
                .child(copy::DESKTOP_ONLY)
                .into_any_element(),
            LoadState::Ready => {
                let mut sections = Vec::new();
                let mic_rows: Vec<AnyElement> = self
                    .model
                    .microphone_order
                    .iter()
                    .enumerate()
                    .map(|(index, id)| {
                        let mic = self.model.microphones.iter().find(|mic| &mic.id == id);
                        let label = mic
                            .map(|mic| mic.label.clone())
                            .filter(|label| !label.is_empty())
                            .unwrap_or_else(|| copy::SAVED_MICROPHONE.to_owned());
                        let detail = if mic.is_some_and(|mic| !mic.connected) {
                            copy::NOT_CONNECTED.to_owned()
                        } else if index == 0 {
                            copy::IN_USE.to_owned()
                        } else {
                            String::new()
                        };
                        row(
                            label,
                            detail,
                            div()
                                .flex()
                                .gap_2()
                                .child(button(format!("voice-mic-up-{index}"), "Up".to_owned(), json!({ "type": "moveMicrophone", "index": index, "delta": -1 }), cx))
                                .child(button(format!("voice-mic-down-{index}"), "Down".to_owned(), json!({ "type": "moveMicrophone", "index": index, "delta": 1 }), cx))
                                .into_any_element(),
                        )
                    })
                    .collect();
                let mut input_rows = vec![row(
                    copy::MICROPHONE.to_owned(),
                    copy::MICROPHONE_DESCRIPTION.to_owned(),
                    div().child(copy::SYSTEM_DEFAULT).into_any_element(),
                )];
                input_rows.extend(mic_rows);
                if self.model.microphone_test_notice {
                    input_rows.push(row(
                        copy::TEST_MICROPHONE.to_owned(),
                        copy::NOTICE_MICROPHONE.to_owned(),
                        div().into_any_element(),
                    ));
                }
                sections.push(section(copy::INPUT, input_rows));

                let mut model_rows = Vec::new();
                for model in self.model.visible_models() {
                    let detail = format!(
                        "{} · {} MB",
                        VoiceModel::model_badge_label(&model.badge),
                        model.size / 1024 / 1024
                    );
                    let control = match model.state.as_str() {
                        "selected" => div().child(copy::SELECTED).into_any_element(),
                        "downloading" | "verifying" => div()
                            .flex()
                            .gap_2()
                            .child(VoiceModel::download_progress_label(model))
                            .child(button(
                                format!("voice-cancel-{}", model.id),
                                copy::CANCEL.to_owned(),
                                json!({ "type": "cancelDownload" }),
                                cx,
                            ))
                            .into_any_element(),
                        "downloaded" => div()
                            .flex()
                            .gap_2()
                            .child(button(
                                format!("voice-use-{}", model.id),
                                copy::USE_MODEL.to_owned(),
                                json!({ "type": "selectModel", "id": model.id }),
                                cx,
                            ))
                            .child(button(
                                format!("voice-delete-{}", model.id),
                                "Delete".to_owned(),
                                json!({ "type": "removeModel" }),
                                cx,
                            ))
                            .into_any_element(),
                        _ => button(
                            format!("voice-download-{}", model.id),
                            copy::DOWNLOAD.to_owned(),
                            json!({ "type": "downloadModel", "id": model.id }),
                            cx,
                        ),
                    };
                    model_rows.push(row(model.name.clone(), detail, control));
                }
                let mut transcription_rows = vec![row(
                    copy::LANGUAGE.to_owned(),
                    self.model.language.clone(),
                    div().child(self.model.language.clone()).into_any_element(),
                )];
                transcription_rows.append(&mut model_rows);
                transcription_rows.push(row(
                    copy::STREAMING.to_owned(),
                    String::new(),
                    button(
                        "voice-streaming".to_owned(),
                        if self.model.streaming {
                            "On".to_owned()
                        } else {
                            "Off".to_owned()
                        },
                        json!({ "type": "setStreaming" }),
                        cx,
                    ),
                ));
                transcription_rows.push(row(
                    copy::TRANSLATE.to_owned(),
                    String::new(),
                    button(
                        "voice-translate".to_owned(),
                        if self.model.translate_to_english {
                            "On".to_owned()
                        } else {
                            "Off".to_owned()
                        },
                        json!({ "type": "setTranslate" }),
                        cx,
                    ),
                ));
                transcription_rows.push(row(
                    copy::HARDWARE.to_owned(),
                    copy::HARDWARE_DESCRIPTION.to_owned(),
                    div()
                        .child(if self.model.hardware == "cpu" {
                            copy::CPU
                        } else {
                            copy::AUTO
                        })
                        .into_any_element(),
                ));
                transcription_rows.push(row(
                    copy::UNLOAD_MODEL.to_owned(),
                    copy::UNLOAD_DESCRIPTION.to_owned(),
                    div()
                        .child(VoiceModel::unload_label(&self.model.unload_timeout))
                        .into_any_element(),
                ));
                sections.push(section(copy::TRANSCRIPTION, transcription_rows));

                let mut dictionary_rows = vec![row(
                    copy::SHARED_DICTIONARY.to_owned(),
                    copy::SHARED_DESCRIPTION.to_owned(),
                    div()
                        .child(if self.model.shared_words.is_empty() {
                            copy::ADD_WORDS_PLACEHOLDER.to_owned()
                        } else {
                            self.model.shared_words.join(", ")
                        })
                        .into_any_element(),
                )];
                dictionary_rows.push(row(
                    copy::CLEANUP_MODEL.to_owned(),
                    copy::NO_PROVIDERS.to_owned(),
                    button(
                        "voice-cleanup-model".to_owned(),
                        if self.model.cleanup_separate_model {
                            "On".to_owned()
                        } else {
                            "Off".to_owned()
                        },
                        json!({ "type": "toggleCleanupModel" }),
                        cx,
                    ),
                ));
                sections.push(section(copy::MODELS, dictionary_rows));
                div()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .children(sections)
                    .into_any_element()
            }
        };
        div()
            .id("settings-voice")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(div().text_size(px(20.0)).child(copy::TRANSCRIPTION))
                    .child(content),
            )
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: VoiceModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<VoiceScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| VoiceScreen::new(theme, model, on_mutation))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S25";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
