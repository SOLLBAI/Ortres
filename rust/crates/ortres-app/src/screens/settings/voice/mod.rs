//! Settings → Voice: microphones, transcription, dictionary and cleanup from
//! `VoiceSettingsPanel.tsx`.
//! The running app reads preferences and the server; `fixture.json` is for tests and pictures.

mod browser;
mod catalog;
mod cloud;
mod live;
mod mic_test;
pub mod strings;
mod view;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;
pub use view::VoiceScreen;

type OnMutation = Arc<dyn Fn(&Value) + Send + Sync>;

/// The order entry that stands for the system's own default microphone.
pub const DEFAULT_MICROPHONE: &str = "default";

/// Names for the language codes the speech models report.
const LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("ar", "Arabic"),
    ("bg", "Bulgarian"),
    ("ca", "Catalan"),
    ("cs", "Czech"),
    ("da", "Danish"),
    ("de", "German"),
    ("el", "Greek"),
    ("en", "English"),
    ("es", "Spanish"),
    ("et", "Estonian"),
    ("fa", "Persian"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("hr", "Croatian"),
    ("hu", "Hungarian"),
    ("id", "Indonesian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("lt", "Lithuanian"),
    ("lv", "Latvian"),
    ("ms", "Malay"),
    ("nl", "Dutch"),
    ("no", "Norwegian"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("sv", "Swedish"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("vi", "Vietnamese"),
    ("yue", "Cantonese"),
    ("zh", "Chinese"),
];

/// The language's name, or its code when the app has no name for it.
pub fn language_label(code: &str) -> String {
    LANGUAGE_NAMES
        .iter()
        .find(|(known, _)| *known == code)
        .map_or_else(|| code.to_owned(), |(_, name)| (*name).to_owned())
}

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
    pub translation: bool,
    pub downloaded: Option<u64>,
    pub description: String,
    /// Words wrong in a hundred of English, where it was measured.
    pub error_percent: Option<f64>,
    pub seconds_per_30s: Option<f64>,
}

/// One entry of a dictionary, as `SpeechCustomWords` stores it.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub term: String,
    pub aliases: Vec<String>,
}

fn words_value(words: &[Word]) -> Value {
    words
        .iter()
        .map(|word| json!({ "term": word.term, "aliases": word.aliases }))
        .collect()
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
    pub silence_filtering: bool,
    pub remove_filler_words: bool,
    pub shortcut_mode: String,
    pub shared_words: Vec<Word>,
    pub project_words: Vec<Word>,
    pub cleanup_enabled: bool,
    pub cleanup_prompt_mode: String,
    pub cleanup_instructions: String,
    pub correction_word: String,
    pub cleanup_separate_model: bool,
    pub advanced_open: bool,
}

impl Default for VoiceModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            can_write: true,
            language: "auto".to_owned(),
            languages: Vec::new(),
            destination: "device".to_owned(),
            cloud_provider: None,
            microphone_order: vec![DEFAULT_MICROPHONE.to_owned()],
            microphones: Vec::new(),
            models: Vec::new(),
            streaming: true,
            hardware: "auto".to_owned(),
            unload_timeout: "min_5".to_owned(),
            translate_to_english: false,
            silence_filtering: true,
            remove_filler_words: true,
            shortcut_mode: "auto".to_owned(),
            shared_words: Vec::new(),
            project_words: Vec::new(),
            cleanup_enabled: false,
            cleanup_prompt_mode: "default".to_owned(),
            cleanup_instructions: String::new(),
            correction_word: String::new(),
            cleanup_separate_model: false,
            advanced_open: false,
        }
    }
}

impl VoiceModel {
    pub fn from_fixture(value: &Value) -> Self {
        let empty = json!({});
        let settings = value.get("settings").unwrap_or(&empty);
        let defaults = Self::default();
        let text = |value: &Value, key: &str, fallback: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .unwrap_or(fallback)
                .to_owned()
        };
        let flag = |value: &Value, key: &str, fallback: bool| {
            value.get(key).and_then(Value::as_bool).unwrap_or(fallback)
        };
        let list = |value: &Value, key: &str| -> Vec<Value> {
            value
                .get(key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        let strings = |value: &Value, key: &str| -> Vec<String> {
            list(value, key)
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        let words = |key: &str| -> Vec<Word> {
            list(settings, key)
                .iter()
                .map(|entry| Word {
                    term: text(entry, "term", ""),
                    aliases: strings(entry, "aliases"),
                })
                .collect()
        };
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if !flag(value, "canManageAccess", true) => LoadState::NoPermission,
            _ => LoadState::Ready,
        };
        let mut microphone_order: Vec<String> = list(settings, "voiceMicrophones")
            .iter()
            .map(|entry| text(entry, "deviceId", DEFAULT_MICROPHONE))
            .collect();
        if !microphone_order.iter().any(|id| id == DEFAULT_MICROPHONE) {
            microphone_order.push(DEFAULT_MICROPHONE.to_owned());
        }
        let prompt = settings.get("speechPostProcessingPrompt").unwrap_or(&empty);
        let destination = value.get("destination").unwrap_or(&empty);
        Self {
            state,
            can_write: flag(value, "canWrite", true),
            language: text(settings, "speechLanguage", &defaults.language),
            languages: strings(value, "languages"),
            destination: text(destination, "kind", &defaults.destination),
            cloud_provider: destination
                .get("provider")
                .and_then(Value::as_str)
                .map(str::to_owned),
            microphone_order,
            microphones: list(value, "microphones")
                .iter()
                .map(|item| Microphone {
                    id: text(item, "id", ""),
                    label: text(item, "label", ""),
                    connected: flag(item, "connected", true),
                })
                .collect(),
            models: list(value, "models")
                .iter()
                .map(|item| SpeechModel {
                    id: text(item, "id", ""),
                    name: text(item, "name", ""),
                    size: item.get("size").and_then(Value::as_u64).unwrap_or(0),
                    state: text(item, "state", "missing"),
                    badge: text(item, "badge", ""),
                    languages: strings(item, "languages"),
                    streaming: flag(item, "streaming", false),
                    translation: flag(item, "translation", false),
                    downloaded: item.get("downloaded").and_then(Value::as_u64),
                    description: text(item, "description", ""),
                    error_percent: item.get("errorPercent").and_then(Value::as_f64),
                    seconds_per_30s: item.get("secondsPer30s").and_then(Value::as_f64),
                })
                .collect(),
            streaming: flag(settings, "speechStreaming", true),
            hardware: text(settings, "speechAcceleration", &defaults.hardware),
            unload_timeout: text(
                settings,
                "speechModelUnloadTimeout",
                &defaults.unload_timeout,
            ),
            translate_to_english: flag(settings, "speechTranslateToEnglish", false),
            silence_filtering: flag(settings, "speechSilenceFiltering", true),
            remove_filler_words: flag(settings, "speechRemoveFillerWords", true),
            shortcut_mode: text(settings, "voiceShortcutMode", &defaults.shortcut_mode),
            shared_words: words("speechCustomWords"),
            project_words: words("speechProjectCustomWords"),
            cleanup_enabled: flag(value, "cleanupGranted", false),
            cleanup_prompt_mode: text(prompt, "mode", &defaults.cleanup_prompt_mode),
            cleanup_instructions: text(prompt, "customInstructions", ""),
            correction_word: text(settings, "speechCorrectionWord", ""),
            cleanup_separate_model: settings
                .get("speechPostProcessingModelSelection")
                .is_some_and(|selection| !selection.is_null()),
            ..defaults
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write
    }

    /// The first microphone of the order that can be used now.
    pub fn microphone_in_use(&self) -> Option<&str> {
        self.microphone_order
            .iter()
            .find(|id| {
                *id == DEFAULT_MICROPHONE
                    || self
                        .microphones
                        .iter()
                        .any(|mic| &mic.id == *id && mic.connected)
            })
            .map(String::as_str)
    }

    pub fn selected_model(&self) -> Option<&SpeechModel> {
        self.models.iter().find(|model| model.state == "selected")
    }

    pub fn download_percent(model: &SpeechModel) -> u64 {
        model.downloaded.map_or(0, |downloaded| {
            (downloaded as f64 / model.size.max(1) as f64 * 100.0).round() as u64
        })
    }

    pub fn download_progress_label(model: &SpeechModel) -> String {
        if model.state == "verifying" {
            return copy::VERIFYING.to_owned();
        }
        copy::DOWNLOADED.replace("{percent}", &Self::download_percent(model).to_string())
    }

    /// The line under a model's name: its languages and its size.
    pub fn model_facts(model: &SpeechModel) -> String {
        let languages = match model.languages.as_slice() {
            [only] => language_label(only),
            many => copy::LANGUAGE_COUNT.replace("{count}", &many.len().to_string()),
        };
        format!("{languages} · {} MB", model.size / 1024 / 1024)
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

    fn microphone_patch(&self) -> Value {
        let entries: Vec<Value> = self
            .microphone_order
            .iter()
            .map(|id| {
                if id == DEFAULT_MICROPHONE {
                    return json!({ "kind": "default" });
                }
                let label = self
                    .microphones
                    .iter()
                    .find(|mic| &mic.id == id)
                    .map_or("", |mic| mic.label.as_str());
                json!({ "kind": "device", "deviceId": id, "label": label })
            })
            .collect();
        json!({ "voiceMicrophones": entries })
    }

    fn set_flag(&mut self, key: &str, next: bool) -> bool {
        let field = match key {
            "speechStreaming" => &mut self.streaming,
            "speechTranslateToEnglish" => &mut self.translate_to_english,
            "speechSilenceFiltering" => &mut self.silence_filtering,
            "speechRemoveFillerWords" => &mut self.remove_filler_words,
            _ => return false,
        };
        *field = next;
        true
    }

    fn set_text(&mut self, key: &str, next: &str) -> bool {
        let field = match key {
            "speechLanguage" => &mut self.language,
            "speechAcceleration" => &mut self.hardware,
            "speechModelUnloadTimeout" => &mut self.unload_timeout,
            "voiceShortcutMode" => &mut self.shortcut_mode,
            "speechCorrectionWord" => &mut self.correction_word,
            _ => return false,
        };
        *field = next.to_owned();
        true
    }

    fn add_words(&mut self, project: bool, typed: &str) -> bool {
        let words = if project {
            &mut self.project_words
        } else {
            &mut self.shared_words
        };
        let before = words.len();
        for term in typed.split([',', '\n']).map(normalize_term) {
            let known = words.iter().any(|word| {
                std::iter::once(&word.term)
                    .chain(&word.aliases)
                    .any(|spelling| spelling.to_lowercase() == term.to_lowercase())
            });
            if !term.is_empty() && term.chars().count() <= 50 && !known && words.len() < 100 {
                words.push(Word {
                    term,
                    aliases: Vec::new(),
                });
            }
        }
        words.len() != before
    }

    pub fn mutate(&mut self, action: Value, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        let text = |key: &str| action.get(key).and_then(Value::as_str);
        let id = text("id").unwrap_or_default().to_owned();
        let project = action.get("project").and_then(Value::as_bool) == Some(true);
        let words_key = if project {
            "speechProjectCustomWords"
        } else {
            "speechCustomWords"
        };
        let patch = match text("type") {
            Some("forgetMicrophone") if !id.is_empty() && id != DEFAULT_MICROPHONE => {
                self.microphone_order.retain(|held| *held != id);
                self.microphone_patch()
            }
            Some("selectModel") => {
                if !self
                    .models
                    .iter()
                    .any(|model| model.id == id && model.state == "downloaded")
                {
                    return;
                }
                for model in &mut self.models {
                    if model.id == id {
                        model.state = "selected".to_owned();
                    } else if model.state == "selected" {
                        model.state = "downloaded".to_owned();
                    }
                }
                json!({ "speechModelId": id })
            }
            Some(kind @ ("downloadModel" | "cancelDownload" | "removeModel")) => {
                let Some(model) = self.models.iter_mut().find(|model| model.id == id) else {
                    return;
                };
                let (next, command) = match (kind, model.state.as_str()) {
                    ("downloadModel", "missing") => ("downloading", "speechModelDownload"),
                    ("cancelDownload", "downloading" | "verifying") => {
                        ("missing", "speechModelCancelDownload")
                    }
                    ("removeModel", "downloaded") => ("missing", "speechModelDelete"),
                    _ => return,
                };
                model.state = next.to_owned();
                model.downloaded = (next == "downloading").then_some(0);
                on_mutation(&json!({ "type": command, "id": id }));
                return;
            }
            Some("moveMicrophone") => {
                let index = action.get("index").and_then(Value::as_u64);
                let delta = action.get("delta").and_then(Value::as_i64);
                let (Some(index), Some(delta)) = (index, delta) else {
                    return;
                };
                let index = index as usize;
                let Some(target) = index
                    .checked_add_signed(delta as isize)
                    .filter(|target| index.max(*target) < self.microphone_order.len())
                else {
                    return;
                };
                self.microphone_order.swap(index, target);
                self.microphone_patch()
            }
            Some("setFlag") => {
                let (Some(key), Some(next)) =
                    (text("key"), action.get("value").and_then(Value::as_bool))
                else {
                    return;
                };
                if !self.set_flag(key, next) {
                    return;
                }
                json!({ key: next })
            }
            Some("setText") => {
                let (Some(key), Some(next)) = (text("key"), text("value")) else {
                    return;
                };
                if !self.set_text(key, next) {
                    return;
                }
                json!({ key: next })
            }
            Some("setCleanupPrompt") => {
                if let Some(mode) = text("mode") {
                    self.cleanup_prompt_mode = mode.to_owned();
                }
                if let Some(instructions) = text("instructions") {
                    self.cleanup_instructions = instructions.to_owned();
                } else if self.cleanup_prompt_mode == "custom"
                    && self.cleanup_instructions.trim().is_empty()
                {
                    self.cleanup_instructions = copy::DEFAULT_CLEANUP_PROMPT.to_owned();
                }
                json!({ "speechPostProcessingPrompt": {
                    "mode": self.cleanup_prompt_mode,
                    "customInstructions": self.cleanup_instructions,
                } })
            }
            Some("addWords") => {
                if !self.add_words(project, text("words").unwrap_or_default()) {
                    return;
                }
                let words = if project {
                    &self.project_words
                } else {
                    &self.shared_words
                };
                json!({ words_key: words_value(words) })
            }
            Some("removeWord") => {
                let words = if project {
                    &mut self.project_words
                } else {
                    &mut self.shared_words
                };
                words.retain(|word| Some(word.term.as_str()) != text("term"));
                json!({ words_key: words_value(words) })
            }
            // Consent to send transcripts is kept on this device, not in the settings.
            Some("chooseCleanup") => {
                let enabled = action.get("value").and_then(Value::as_bool) == Some(true);
                self.cleanup_enabled = enabled;
                on_mutation(&json!({ "type": "chooseTranscriptCleanup", "enabled": enabled }));
                return;
            }
            // Choosing a separate model needs the providers, which this page does not have yet.
            Some("useTextGenerationModel") => {
                self.cleanup_separate_model = false;
                json!({ "speechPostProcessingModelSelection": null })
            }
            Some("toggleAdvanced") => {
                self.advanced_open = !self.advanced_open;
                return;
            }
            Some("saveCloudKey") => {
                if let Some(provider) = text("provider") {
                    self.destination = "cloud".to_owned();
                    self.cloud_provider = Some(provider.to_owned());
                    on_mutation(&json!({ "type": "saveCloudSpeechKey", "provider": provider }));
                }
                return;
            }
            Some("removeCloudKey") => {
                self.cloud_provider = None;
                self.destination = "off".to_owned();
                on_mutation(&json!({ "type": "removeCloudSpeechKey" }));
                return;
            }
            _ => return,
        };
        on_mutation(&json!({ "type": "updateSettings", "patch": patch }));
    }
}

/// `normalizeTerm` from `VoiceSettingsPanel.tsx`: collapse whitespace.
pub fn normalize_term(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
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

pub const SCREEN_ID: &str = "S25";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    let theme = shell.theme().clone();
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        VoiceScreen::live(theme, cx)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
