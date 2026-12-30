//! What a client sends to be written down or cleaned up: the schemas of
//! `packages/contracts/src/speech.ts`, `decodeSpeechPcmRequest` of `packages/shared/src/speech.ts`
//! and `decodeSpeechPcm` of `SpeechService.ts`.

use serde_json::{Map, Value};

use super::custom_words::{CustomWord, utf16_length};
use crate::server_settings_codec::decode_custom_words;

/// `MAX_SPEECH_BYTES`: five minutes of samples at 16 kHz.
pub const MAX_SPEECH_BYTES: usize = 16_000 * 4 * 300;
/// `SPEECH_MAX_OPTIONS_BYTES`.
pub const MAX_OPTIONS_BYTES: usize = 128_000;

/// `SpeechTranscriptionOptions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptionOptions {
    pub language: String,
    /// No cloud provider is asked to.
    pub translate_to_english: bool,
    pub custom_words: Vec<CustomWord>,
    pub hints: Vec<String>,
    pub remove_filler_words: bool,
    /// The cue that a later cleanup needs, so it must stay in the text.
    pub correction_word: Option<String>,
    pub silence_filtering: bool,
}

/// `EnvironmentSpeechPostProcessingRequest`.
#[derive(Debug, Clone, PartialEq)]
pub struct PostProcessingRequest {
    pub custom_words: Vec<CustomWord>,
    /// `None` when the default instructions are asked for.
    pub custom_instructions: Option<String>,
    pub correction_word: Option<String>,
    pub transcript: String,
    pub draft: Draft,
}

/// The text that the words go into, with the selection in UTF-16 units.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    pub text: String,
    pub selection: (f64, f64),
}

fn text(value: &Value, shortest: usize, longest: usize) -> Option<String> {
    let text = value.as_str()?;
    let fits = (shortest..=longest).contains(&utf16_length(text));
    fits.then(|| text.to_owned())
}

/// `optionalKey`: one that is there must decode.
fn optional<T>(
    fields: &Map<String, Value>,
    key: &str,
    decode: impl FnOnce(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match fields.get(key) {
        Some(value) => decode(value).map(Some),
        None => Some(None),
    }
}

fn custom_words(value: &Value) -> Option<Vec<CustomWord>> {
    let entries = decode_custom_words(value)?;
    let entries = entries.as_array()?.iter().map(|entry| {
        let aliases = entry.get("aliases")?.as_array()?.iter();
        Some(CustomWord {
            term: entry.get("term")?.as_str()?.to_owned(),
            aliases: aliases
                .map(|alias| alias.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
        })
    });
    entries.collect()
}

fn hints(value: &Value) -> Option<Vec<String>> {
    let hints = value.as_array().filter(|hints| hints.len() <= 8)?;
    hints.iter().map(|hint| text(hint, 1, 50)).collect()
}

fn correction_word(fields: &Map<String, Value>) -> Option<Option<String>> {
    optional(fields, "speechCorrectionWord", |word| text(word, 0, 50))
}

impl TranscriptionOptions {
    pub fn decode(encoded: &Value) -> Option<Self> {
        let fields = encoded.as_object()?;
        let silence = optional(fields, "speechSilenceFiltering", Value::as_bool)?;
        Some(Self {
            language: text(fields.get("speechLanguage")?, 2, 16)?,
            translate_to_english: fields.get("speechTranslateToEnglish")?.as_bool()?,
            custom_words: custom_words(fields.get("speechCustomWords")?)?,
            hints: optional(fields, "speechHints", hints)?.unwrap_or_default(),
            remove_filler_words: fields.get("speechRemoveFillerWords")?.as_bool()?,
            correction_word: correction_word(fields)?,
            silence_filtering: silence.unwrap_or(true),
        })
    }
}

impl PostProcessingRequest {
    pub fn decode(encoded: &Value) -> Option<Self> {
        let options = encoded.get("options")?.as_object()?;
        let prompt = options.get("speechPostProcessingPrompt")?;
        let instructions = text(prompt.get("customInstructions")?, 0, 10_000)?;
        let custom_instructions = match prompt.get("mode")?.as_str()? {
            "default" => None,
            "custom" => Some(instructions),
            _ => return None,
        };
        let draft = encoded.get("draft")?;
        let selection = draft.get("selection")?;
        Some(Self {
            custom_words: custom_words(options.get("speechCustomWords")?)?,
            custom_instructions,
            correction_word: correction_word(options)?,
            transcript: text(encoded.get("transcript")?, 0, 100_000)?,
            draft: Draft {
                text: text(draft.get("text")?, 0, 100_000)?,
                selection: (
                    selection.get("start")?.as_f64()?,
                    selection.get("end")?.as_f64()?,
                ),
            },
        })
    }
}

/// `decodeSpeechPcmRequest`: four bytes with the length of the options, the options, the sound.
pub fn decode_speech_pcm_request(body: &[u8]) -> Option<(TranscriptionOptions, &[u8])> {
    let (length, rest) = body.split_first_chunk::<4>()?;
    let length = usize::try_from(u32::from_le_bytes(*length)).ok()?;
    if length > MAX_OPTIONS_BYTES || length >= rest.len() {
        return None;
    }
    let (options, pcm) = rest.split_at(length);
    // `TextDecoder` drops the mark.
    let options = options.strip_prefix(b"\xef\xbb\xbf").unwrap_or(options);
    let options = serde_json::from_slice(options).ok()?;
    Some((TranscriptionOptions::decode(&options)?, pcm))
}

/// `decodeSpeechPcm`: samples from -1 to 1.
pub fn decode_speech_pcm(pcm: &[u8]) -> Option<Vec<f32>> {
    if pcm.is_empty() || pcm.len() > MAX_SPEECH_BYTES || !pcm.len().is_multiple_of(4) {
        return None;
    }
    let samples = pcm.chunks_exact(4).map(|bytes| {
        let sample = f32::from_le_bytes(bytes.try_into().ok()?);
        (-1.0..=1.0).contains(&sample).then_some(sample)
    });
    samples.collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    /// `DEFAULT_SPEECH_TRANSCRIPTION_OPTIONS`.
    pub(crate) fn default_options() -> Value {
        json!({
            "speechLanguage": "auto",
            "speechTranslateToEnglish": false,
            "speechCustomWords": [],
            "speechRemoveFillerWords": true,
            "speechSilenceFiltering": true,
        })
    }

    /// `encodeSpeechPcmRequest`.
    pub(crate) fn encoded(options: &Value, samples: &[f32]) -> Vec<u8> {
        let options = options.to_string();
        let length = u32::try_from(options.len()).unwrap();
        let mut body = length.to_le_bytes().to_vec();
        body.extend(options.bytes());
        body.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
        body
    }

    fn with(key: &str, value: Value) -> Value {
        let mut options = default_options();
        options[key] = value;
        options
    }

    #[test]
    fn reads_the_options_and_the_sound() {
        let body = encoded(&default_options(), &[0.5]);
        let (options, pcm) = decode_speech_pcm_request(&body).unwrap();
        assert_eq!(options.language, "auto");
        assert!(options.silence_filtering && options.remove_filler_words);
        assert_eq!(decode_speech_pcm(pcm), Some(vec![0.5]));

        for refused in [
            Vec::new(),
            vec![0, 0, 0],
            // No sound behind the options.
            encoded(&default_options(), &[]),
            // Longer options than there are bytes, or than are allowed.
            vec![9, 0, 0, 0, b'{', b'}'],
            [&128_001_u32.to_le_bytes()[..], &[b' '; 128_010]].concat(),
            vec![2, 0, 0, 0, b'{', 0xff, 0],
            vec![2, 0, 0, 0, b'{', b'}', 0],
        ] {
            assert_eq!(decode_speech_pcm_request(&refused), None);
        }
    }

    #[test]
    fn checks_the_options_as_the_contract_does() {
        let decode = |options: Value| TranscriptionOptions::decode(&options);
        let mut older = default_options();
        older
            .as_object_mut()
            .unwrap()
            .remove("speechSilenceFiltering");
        assert!(decode(older).unwrap().silence_filtering);
        let word = |term: &str| json!([{ "term": term, "aliases": ["or tress"] }]);
        let options = decode(with("speechCustomWords", word("Ortres"))).unwrap();
        assert_eq!(options.custom_words[0].aliases, ["or tress"]);
        for (key, value) in [
            ("speechLanguage", json!("a")),
            ("speechLanguage", json!("a".repeat(17))),
            ("speechTranslateToEnglish", Value::Null),
            ("speechCustomWords", word("")),
            ("speechCustomWords", word("OR TRESS")),
            ("speechHints", json!([""])),
            ("speechHints", json!(vec!["a"; 9])),
            ("speechHints", Value::Null),
            ("speechCorrectionWord", json!("a".repeat(51))),
            ("speechSilenceFiltering", Value::Null),
        ] {
            assert_eq!(decode(with(key, value.clone())), None, "{key} {value}");
        }
    }

    #[test]
    fn refuses_sound_that_is_not_samples() {
        let bytes = |sample: f32| sample.to_le_bytes().to_vec();
        for refused in [
            Vec::new(),
            vec![0; 3],
            bytes(1.5),
            bytes(f32::NAN),
            bytes(f32::INFINITY),
            vec![0; MAX_SPEECH_BYTES + 4],
        ] {
            assert_eq!(decode_speech_pcm(&refused), None);
        }
    }
}
