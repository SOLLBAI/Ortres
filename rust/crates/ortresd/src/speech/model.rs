//! `apps/server/src/speech/model.ts`, `silero.ts` and `nativeLanguage.ts`: the models that the
//! server's own computer can write recordings down with.

use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::Value;

const DEFAULT_MODEL: &str = "handy-computer/parakeet-unified-en-0.6b-gguf";

/// What a download has to be.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ModelFile {
    pub id: String,
    pub revision: String,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechModel {
    #[serde(flatten)]
    pub file: ModelFile,
    pub name: String,
    pub description: String,
    pub languages: Vec<String>,
    pub benchmark: Value,
    pub recommended: bool,
    pub supports_streaming: bool,
    pub supports_language_detection: bool,
    pub supports_translation: bool,
}

/// `apps/server/scripts/sync-speech-catalog.ts` writes the file.
static CATALOG: LazyLock<Vec<SpeechModel>> = LazyLock::new(|| {
    #[derive(Deserialize)]
    struct Catalog {
        models: Vec<SpeechModel>,
    }
    let catalog = serde_json::from_str::<Catalog>(include_str!("catalog.json"));
    catalog.map(|catalog| catalog.models).unwrap_or_default()
});

/// Finds the pauses. MIT-licensed, and no model of its own to the user.
pub static SILERO_VAD: LazyLock<ModelFile> = LazyLock::new(|| ModelFile {
    id: "handy-computer/silero-vad-v6.2-gguf".to_owned(),
    revision: "97bbd75179f535e4708bccdf61e9278b8b60dfc7".to_owned(),
    filename: "silero-vad-v6.2-F32.gguf".to_owned(),
    size: 1_241_056,
    sha256: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6".to_owned(),
});

pub fn catalog() -> &'static [SpeechModel] {
    &CATALOG
}

/// The model of the settings, or the usual one when they name one that is not offered.
pub fn selected<'a>(models: &'a [SpeechModel], id: &str) -> Option<&'a SpeechModel> {
    let named = |id: &str| models.iter().find(|model| model.file.id == id);
    named(id)
        .or_else(|| named(DEFAULT_MODEL))
        .or_else(|| models.first())
}

/// `effectiveSpeechLanguage` of `packages/shared/src/speech.ts`.
pub fn effective_language(model: &SpeechModel, intent: &str) -> String {
    let languages = &model.languages;
    if let [only] = languages.as_slice() {
        return only.clone();
    }
    let has = |language: &str| languages.iter().any(|known| known == language);
    if intent != "auto" && has(intent) {
        return intent.to_owned();
    }
    if model.supports_language_detection {
        return "auto".to_owned();
    }
    if has("en") {
        return "en".to_owned();
    }
    languages
        .first()
        .map_or_else(|| "auto".to_owned(), String::clone)
}

/// `nativeSpeechLanguage`: `language` as the loaded model spells it, which takes no other spelling.
/// Nemotron Streaming 3.5 lists `de-DE` where the catalog says `de`.
pub fn native_language(advertised: &[String], language: &str) -> Option<String> {
    if language == "auto" {
        return None;
    }
    let tag = |value: &str| value.to_lowercase().replace('_', "-");
    let wanted = tag(language);
    let find = |fits: &dyn Fn(&str) -> bool| advertised.iter().find(|entry| fits(entry)).cloned();
    find(&|entry| entry == language)
        .or_else(|| find(&|entry| tag(entry) == wanted))
        .or_else(|| {
            let is_base = |entry: &str| tag(entry).split('-').next() == Some(wanted.as_str());
            if wanted.contains('-') {
                None
            } else {
                find(&is_base)
            }
        })
        .or_else(|| Some(language.to_owned()))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn reads_the_whole_catalog() {
        let file: Value = serde_json::from_str(include_str!("catalog.json")).unwrap();
        assert_eq!(catalog().len(), file["models"].as_array().unwrap().len());
        let usual = selected(catalog(), "not offered").unwrap();
        assert_eq!(usual.file.id, DEFAULT_MODEL);
        assert_eq!(usual.file.sha256.len(), 64);
        assert!(usual.supports_streaming);
    }

    #[test]
    fn hears_the_language_that_the_model_knows() {
        let model = |languages: &[&str], detects: bool| SpeechModel {
            languages: languages.iter().map(|it| (*it).to_owned()).collect(),
            supports_language_detection: detects,
            ..catalog()[0].clone()
        };
        for (languages, detects, intent, expected) in [
            (&["en"][..], false, "vi", "en"),
            (&["en", "vi"], true, "vi", "vi"),
            (&["en", "vi"], true, "auto", "auto"),
            (&["en", "vi"], true, "fr", "auto"),
            (&["vi", "en"], false, "fr", "en"),
            (&["vi", "de"], false, "auto", "vi"),
        ] {
            let heard = effective_language(&model(languages, detects), intent);
            assert_eq!(heard, expected, "{languages:?} {intent}");
        }
    }

    #[test]
    fn spells_the_language_as_the_model_does() {
        let advertised = ["en-US", "de-DE", "de-AT", "zh_CN"].map(str::to_owned);
        for (language, expected) in [
            ("auto", None),
            ("de", Some("de-DE")),
            ("de-AT", Some("de-AT")),
            ("zh-cn", Some("zh_CN")),
            // The model reports what it does not know.
            ("en-GB", Some("en-GB")),
            ("fr", Some("fr")),
        ] {
            let spelled = native_language(&advertised, language);
            assert_eq!(spelled.as_deref(), expected, "{language}");
        }
    }
}
