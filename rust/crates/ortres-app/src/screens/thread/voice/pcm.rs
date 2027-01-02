//! What happens to the samples: mono, 16 kHz, a level for the meter, and the request that sends
//! them. Follows `pcmResampler.ts`, `pcmWorklet.ts` and `encodeSpeechPcmRequest`.

use std::f64::consts::PI;

use serde_json::{Value, json};

pub const RATE: u32 = 16_000;
/// `VOICE_RECORDING_LIMIT_SECONDS`.
pub const LIMIT_SECONDS: usize = 5 * 60;
const LIMIT: usize = RATE as usize * LIMIT_SECONDS;

/// What went wrong with an open microphone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Disconnected,
    Failed,
}

/// Low-pass before downsampling, keeping filter and sample phase across capture blocks.
struct Resampler {
    coefficients: Vec<f64>,
    history: Vec<f32>,
    position: usize,
    phase: f64,
    ratio: f64,
}

impl Resampler {
    fn new(rate: u32) -> Self {
        let taps: usize = if rate == RATE { 1 } else { 63 };
        let middle = (taps - 1) as f64 / 2.0;
        let cutoff = 7_200.0 / f64::from(rate);
        let mut coefficients: Vec<f64> = (0..taps)
            .map(|at| {
                let x = at as f64 - middle;
                let sinc = if x == 0.0 {
                    2.0 * cutoff
                } else {
                    (2.0 * PI * cutoff * x).sin() / (PI * x)
                };
                let window = if middle == 0.0 {
                    1.0
                } else {
                    0.54 - 0.46 * (PI * at as f64 / middle).cos()
                };
                sinc * window
            })
            .collect();
        let sum: f64 = coefficients.iter().sum();
        coefficients.iter_mut().for_each(|it| *it /= sum);
        Self {
            history: vec![0.0; taps],
            coefficients,
            position: 0,
            phase: 0.0,
            ratio: f64::from(rate) / f64::from(RATE),
        }
    }

    fn push(&mut self, sample: f32) -> Option<f32> {
        if let Some(slot) = self.history.get_mut(self.position) {
            *slot = sample;
        }
        let taps = self.history.len();
        let mut output = None;
        self.phase += 1.0;
        if self.phase >= self.ratio {
            self.phase -= self.ratio;
            let value: f64 = self
                .coefficients
                .iter()
                .enumerate()
                .filter_map(|(tap, coefficient)| {
                    let at = (self.position + taps - tap) % taps;
                    Some(f64::from(*self.history.get(at)?) * coefficient)
                })
                .sum();
            output = Some(value.clamp(-1.0, 1.0) as f32);
        }
        self.position = (self.position + 1) % taps;
        output
    }
}

/// One recording as it comes in.
#[derive(Default)]
pub struct Capture {
    resampler: Option<Resampler>,
    channels: usize,
    rate: u32,
    samples: Vec<f32>,
    energy: f64,
    counted: u32,
    /// Between 0 and 1.
    pub level: f32,
    pub fault: Option<Fault>,
}

impl Capture {
    /// Takes the source's format. `false` below 16 kHz, which cannot be sent.
    pub fn listen(&mut self, rate: u32, channels: u16) -> bool {
        if rate < RATE || channels == 0 {
            return false;
        }
        self.rate = rate;
        self.channels = usize::from(channels);
        self.resampler = Some(Resampler::new(rate));
        true
    }

    /// Takes interleaved samples in the source's format.
    pub fn feed(&mut self, interleaved: &[f32]) {
        let Some(resampler) = &mut self.resampler else {
            return;
        };
        for frame in interleaved.chunks_exact(self.channels) {
            let mono = frame.iter().sum::<f32>() / self.channels as f32;
            self.energy += f64::from(mono) * f64::from(mono);
            self.counted += 1;
            if self.counted >= self.rate / 20 {
                let target = ((self.energy / f64::from(self.counted)).sqrt() * 4.0).min(1.0);
                // Soften brief peaks without delaying the meter.
                let constant = if target > f64::from(self.level) {
                    0.075
                } else {
                    0.2
                };
                let decay = (-f64::from(self.counted) / f64::from(self.rate) / constant).exp();
                self.level = (target + (f64::from(self.level) - target) * decay) as f32;
                self.energy = 0.0;
                self.counted = 0;
            }
            if let Some(sample) = resampler.push(mono)
                && self.samples.len() < LIMIT
            {
                self.samples.push(sample);
            }
        }
    }

    pub fn is_full(&self) -> bool {
        self.samples.len() >= LIMIT
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// The samples from `start` on, as the server reads them.
    pub fn since(&self, start: usize) -> (Vec<u8>, usize) {
        let new = self.samples.get(start..).unwrap_or_default();
        let bytes = new.iter().flat_map(|sample| sample.to_le_bytes()).collect();
        (bytes, self.samples.len())
    }

    /// The samples as they are, for playing them back.
    pub fn take_samples(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.samples)
    }

    /// The samples as the server reads them: little-endian 32-bit floats.
    pub fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.samples)
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect()
    }
}

/// `SpeechTranscriptionOptions` from this device's preferences and the server's shared words.
pub fn options(preferences: &Value, server: &Value, project: Option<&str>) -> Value {
    let flag = |key: &str, default: bool| preferences[key].as_bool().unwrap_or(default);
    let words = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let mut vocabulary = words(&server["speechProjectCustomWords"]);
    vocabulary.extend(words(&preferences["speechCustomWords"]));
    vocabulary.truncate(100);
    let mut options = json!({
        "speechLanguage": preferences["speechLanguage"].as_str().unwrap_or("auto"),
        "speechTranslateToEnglish": flag("speechTranslateToEnglish", false),
        "speechCustomWords": vocabulary,
        "speechRemoveFillerWords": flag("speechRemoveFillerWords", true),
        "speechSilenceFiltering": flag("speechSilenceFiltering", true),
    });
    let cue = preferences["speechCorrectionWord"].as_str().unwrap_or("");
    if !cue.is_empty() {
        options["speechCorrectionWord"] = json!(cue);
    }
    let hints: Vec<String> = [cue, project.unwrap_or_default()]
        .into_iter()
        .map(|it| it.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|it| !it.is_empty() && it.chars().count() <= 50)
        .collect();
    if !hints.is_empty() {
        options["speechHints"] = json!(hints);
    }
    options
}

/// A four-byte length, the options as JSON, then the samples.
pub fn request(options: &Value, pcm: &[u8]) -> Vec<u8> {
    let options = options.to_string();
    let mut body = Vec::with_capacity(4 + options.len() + pcm.len());
    body.extend_from_slice(
        &u32::try_from(options.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    body.extend_from_slice(options.as_bytes());
    body.extend_from_slice(pcm);
    body
}

/// Languages written without spaces between words.
const SPACELESS: [&str; 7] = ["ja", "zh", "yue", "th", "lo", "km", "my"];

/// Scripts whose words are not separated by spaces, so automatic language keeps them joined.
fn spaceless_script(it: char) -> bool {
    matches!(
        it as u32,
        0x0E00..=0x0E7F // Thai
            | 0x0E80..=0x0EFF // Lao
            | 0x1000..=0x109F | 0xAA60..=0xAA7F | 0xA9E0..=0xA9FF // Myanmar
            | 0x1780..=0x17FF | 0x19E0..=0x19FF // Khmer
            | 0x2E80..=0x2FFF // CJK radicals and Kangxi
            | 0x3000..=0x30FF // CJK symbols, Hiragana, Katakana
            | 0x3100..=0x312F | 0x31A0..=0x31BF | 0x31F0..=0x31FF // Bopomofo, Katakana extensions
            | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF // Han
            | 0x20000..=0x3FFFF // Han, Kana and other CJK extensions
            | 0xFF66..=0xFF9F // halfwidth Katakana
    )
}

fn is_currency(character: char) -> bool {
    matches!(
        character,
        '$' | '¢'
            | '£'
            | '¤'
            | '¥'
            | '֏'
            | '؋'
            | '߾'
            | '߿'
            | '৳'
            | '৻'
            | '૱'
            | '௹'
            | '฿'
            | '៛'
            | '﷼'
            | '＄'
            | '￠'
            | '￡'
            | '￥'
            | '￦'
    ) || ('\u{20a0}'..='\u{20cf}').contains(&character)
}

fn is_emoji(character: char) -> bool {
    let code = character as u32;
    matches!(
        code,
        0x1f000..=0x1faff
            | 0x2300..=0x23ff
            | 0x2600..=0x27bf
            | 0x2b00..=0x2bff
            | 0x00a9
            | 0x00ae
            | 0x203c
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x3030
            | 0x303d
            | 0x3297
            | 0x3299
            | 0xfe0f
            | 0x200d
            | 0x20e3
    )
}

fn is_punctuation_start(character: char) -> bool {
    character.is_ascii_punctuation()
        || matches!(
            character,
            '…' | '“'
                | '”'
                | '‘'
                | '’'
                | '„'
                | '«'
                | '»'
                | '‹'
                | '›'
                | '।'
                | '॥'
                | '،'
                | '؛'
                | '؟'
                | '۔'
        )
}

fn before_ends_a_word(
    before: &str,
    transcript: &str,
    language: &str,
    word: impl Fn(char) -> bool,
) -> bool {
    let Some(left) = before.chars().last() else {
        return false;
    };
    if word(left) || ".!?,:;)]}'\"…।॥،؛؟۔".contains(left) {
        return true;
    }
    let rest = &before[..before.len() - left.len_utf8()];
    let non_punctuation = transcript
        .chars()
        .next()
        .is_some_and(|character| !is_punctuation_start(character));
    let symbol_ends = if is_emoji(left) {
        true
    } else if left == '\u{fe0f}' {
        rest.chars().last().is_some_and(is_emoji)
    } else if matches!(left, '°' | '℃' | '℉') {
        true
    } else if matches!(left, '%' | '‰' | '‱' | '٪') {
        rest.trim_end_matches(|character: char| character.is_whitespace())
            .chars()
            .last()
            .is_some_and(|character| character.is_numeric())
    } else if is_currency(left) {
        let preceding = if left == '$' {
            rest.strip_suffix('\u{a0}')
                .or_else(|| rest.strip_suffix('\u{202f}'))
                .unwrap_or(rest)
        } else {
            rest.trim_end_matches(|character: char| character.is_whitespace())
        };
        preceding
            .chars()
            .last()
            .is_some_and(|character| character.is_numeric())
    } else {
        false
    };
    if symbol_ends {
        return non_punctuation;
    }
    if matches!(left, '“' | '”' | '«' | '»' | '‹' | '›' | '…') {
        let french = language == "fr";
        let context = if french && matches!(left, '«' | '‹') {
            return non_punctuation;
        } else if french && matches!(left, '»' | '›') {
            rest.trim_end_matches(|character: char| character.is_whitespace())
        } else if matches!(left, '»' | '›') {
            rest.strip_suffix('\u{a0}')
                .or_else(|| rest.strip_suffix('\u{202f}'))
                .unwrap_or(rest)
        } else {
            rest
        };
        let closed_after_word = context.chars().last().is_some_and(|previous| {
            !previous.is_whitespace()
                && !matches!(
                    previous,
                    '“' | '‘' | '„' | '«' | '‹' | '(' | '[' | '{' | '<'
                )
        });
        return closed_after_word && non_punctuation;
    }
    false
}

fn after_begins_a_word(after: &str, language: &str, word: impl Fn(char) -> bool) -> bool {
    let Some(right) = after.chars().next() else {
        return false;
    };
    if word(right) || "([{'\"".contains(right) {
        return true;
    }
    if !matches!(right, '“' | '”' | '«' | '»' | '‹' | '›' | '„') {
        return false;
    }
    let rest = &after[right.len_utf8()..];
    let next = rest.chars().next();
    let alphanumeric = |character: char| word(character) || character.is_numeric();
    if next.is_some_and(alphanumeric) {
        return true;
    }
    language == "fr"
        && matches!(right, '«' | '‹')
        && next.is_some_and(char::is_whitespace)
        && rest
            .trim_start_matches(|character: char| character.is_whitespace())
            .chars()
            .next()
            .is_some_and(alphanumeric)
}

/// The transcript with the spaces that keep it apart from the words around the caret.
pub fn spaced(before: &str, after: &str, transcript: &str, language: &str) -> String {
    let text = transcript.trim();
    let language = language.split(['-', '_']).next().unwrap_or_default();
    if text.is_empty() || SPACELESS.contains(&language) {
        return text.to_owned();
    }
    let auto = language == "auto";
    let word = |it: char| {
        if auto {
            it.is_alphanumeric() && !spaceless_script(it)
        } else {
            it.is_alphanumeric()
        }
    };
    let separated = |it: Option<char>| !auto || it.is_some_and(|it| word(it));
    let (left, right) = (before.chars().last(), after.chars().next());
    let ends = before_ends_a_word(before, text, language, word);
    let begins = after_begins_a_word(after, language, word);
    let lead = separated(text.chars().next()) && ends && right.is_none_or(char::is_whitespace);
    let trail = separated(text.chars().last()) && begins && left.is_none_or(char::is_whitespace);
    format!(
        "{}{text}{}",
        if lead { " " } else { "" },
        if trail { " " } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::spaced;

    #[test]
    fn automatic_language_spaces_scripts_that_use_spaces_between_words() {
        for (before, transcript) in [
            ("مرحبا", "كيف حالك"),
            ("كيف حالك؟", "أنا بخير"),
            ("पहले", "कोड देखो"),
            ("मैं ठीक हूँ।", "आप कैसे हैं"),
            ("আগে", "কোড দেখো"),
        ] {
            let spaced = spaced(before, "", transcript, "auto");
            let joined = format!("{before}{spaced}");
            assert_eq!(
                joined,
                format!("{before} {transcript}"),
                "{before} + {transcript}"
            );
        }
    }

    #[test]
    fn automatic_language_keeps_spaceless_scripts_joined() {
        for (before, transcript) in [
            ("这是", "测试"),
            ("你好", "世界"),
            ("修正キャッシュ", "テストも"),
            ("สวัสดี", "ครับ"),
        ] {
            assert_eq!(spaced(before, "", transcript, "auto"), transcript);
            assert_eq!(
                format!("{before}{}", spaced(before, "", transcript, "auto")),
                format!("{before}{transcript}")
            );
        }
    }
}
