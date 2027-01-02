//! `apps/server/src/speech/fillerWords.ts`.

use std::sync::LazyLock;

use ortres_shared::js_text::{is_js_space, js_trim};
use regex::Regex;

use super::custom_words::{fold, stands_at};

const UNIVERSAL_FILLER_WORDS: [&str; 13] = [
    "uh", "uhm", "umm", "uhh", "uhhh", "ehh", "ehm", "ahm", "hmm", "hm", "mmm", "хм", "ммм",
];

fn filler_words_of(language: &str) -> &'static [&'static str] {
    match language {
        "en" => &["um", "ah", "eh"],
        "de" => &["äh", "ähm"],
        "fr" => &["euh"],
        _ => &[],
    }
}

/// `[\p{L}\p{N}_]`.
fn is_word_character(character: char) -> bool {
    static WORD: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}_]$").ok());
    if character.is_ascii() {
        return character.is_ascii_alphanumeric() || character == '_';
    }
    let word = WORD.as_ref();
    word.is_some_and(|word| word.is_match(character.encode_utf8(&mut [0; 4])))
}

fn is_sentence_punctuation(character: char) -> bool {
    matches!(
        character,
        '.' | ','
            | '!'
            | '?'
            | ';'
            | ':'
            | '…'
            | '，'
            | '。'
            | '！'
            | '？'
            | '；'
            | '：'
            | '、'
            | '｡'
    )
}

fn is_sentence_end(character: char) -> bool {
    matches!(character, '.' | '!' | '?' | '…' | '。' | '！' | '？' | '｡')
}

fn is_comma(character: char) -> bool {
    matches!(character, ',' | '，' | '、' | '､' | '،')
}

fn is_blank(character: char) -> bool {
    is_js_space(character) && !matches!(character, '\r' | '\n')
}

fn boundary_before(text: &[char], at: usize) -> bool {
    at == 0 || is_js_space(text[at - 1]) || is_sentence_punctuation(text[at - 1])
}

fn boundary_after(text: &[char], end: usize) -> bool {
    text.get(end)
        .is_none_or(|c| is_js_space(*c) || is_sentence_punctuation(*c))
}

fn inside_protected_token(text: &[char], at: usize, end: usize) -> bool {
    let mut left = at;
    while left > 0 && !is_js_space(text[left - 1]) {
        left -= 1;
    }
    let mut right = end;
    while right < text.len() && !is_js_space(text[right]) {
        right += 1;
    }
    if text[left..right]
        .iter()
        .any(|character| matches!(character, '@' | '/' | '\\'))
    {
        return true;
    }
    (left + 1..right.saturating_sub(1)).any(|index| {
        text[index] == '.'
            && is_word_character(text[index - 1])
            && is_word_character(text[index + 1])
    })
}

fn ends_with_comma(output: &str) -> bool {
    output.chars().last().is_some_and(is_comma)
}

fn trim_trailing_blanks(output: &mut String) {
    while output.chars().last().is_some_and(is_blank) {
        output.pop();
    }
}

fn folded(word: &str) -> Vec<char> {
    word.chars().map(fold).collect()
}

struct Words {
    fillers: Vec<Vec<char>>,
    /// The words of the correction cue, with any space between them.
    cue: Vec<Vec<char>>,
}

impl Words {
    /// Where the cue that starts at `at` ends.
    fn end_of_cue(&self, text: &[char], at: usize) -> Option<usize> {
        let (first, rest) = self.cue.split_first()?;
        let is_space = |at: usize| text.get(at).copied().is_some_and(is_js_space);
        let mut end = stands_at(text, at, first).then_some(at + first.len())?;
        for word in rest {
            if !is_space(end) {
                return None;
            }
            while is_space(end) {
                end += 1;
            }
            end = stands_at(text, end, word).then_some(end + word.len())?;
        }
        let is_whole = !text.get(end).copied().is_some_and(is_word_character);
        is_whole.then_some(end)
    }

    /// Where the filler that starts at `at` ends, with the comma or period behind it.
    fn end_of_filler(&self, text: &[char], at: usize) -> Option<(usize, Option<char>)> {
        if !boundary_before(text, at) {
            return None;
        }
        let ends = self.fillers.iter().filter_map(|filler| {
            let end = stands_at(text, at, filler).then_some(at + filler.len())?;
            if !boundary_after(text, end) || inside_protected_token(text, at, end) {
                return None;
            }
            Some(end)
        });
        let end = ends.min()?;
        let mark = text
            .get(end)
            .copied()
            .filter(|character| is_sentence_end(*character) || is_comma(*character));
        Some((end + usize::from(mark.is_some()), mark))
    }
}

/// Runs of spaces become one, and those beside a line break go.
fn tidied(text: &str) -> String {
    let is_break = |c: Option<char>| matches!(c, Some('\r' | '\n'));
    let mut output = String::with_capacity(text.len());
    let mut spaces = String::new();
    let mut before = None;
    for next in text.chars().map(Some).chain([None]) {
        if let Some(space) = next.filter(|c| is_js_space(*c) && !is_break(next)) {
            spaces.push(space);
            continue;
        }
        if !is_break(before) && !is_break(next) {
            let is_run = spaces.chars().nth(1).is_some();
            output.push_str(if is_run { " " } else { &spaces });
        }
        spaces.clear();
        output.extend(next);
        before = next;
    }
    js_trim(&output).to_owned()
}

/// `removeSpeechFillerWords`. A spoken `correction_cue` stays, also where it holds a filler.
pub fn remove_speech_filler_words(
    text: &str,
    language: &str,
    correction_cue: Option<&str>,
) -> String {
    let base = language.split(['-', '_']).next().unwrap_or_default();
    let of_language = filler_words_of(&base.to_lowercase());
    let cue = correction_cue.unwrap_or_default().split(is_js_space);
    let words = Words {
        fillers: UNIVERSAL_FILLER_WORDS
            .iter()
            .chain(of_language)
            .map(|word| folded(word))
            .collect(),
        cue: cue.filter(|word| !word.is_empty()).map(folded).collect(),
    };
    let characters: Vec<char> = text.chars().collect();
    let mut output = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(character) = characters.get(at).copied() {
        let starts_word = at == 0 || !is_word_character(characters[at - 1]);
        if starts_word && let Some(end) = words.end_of_cue(&characters, at) {
            output.extend(&characters[at..end]);
            at = end;
        } else if let Some((end, mark)) = words.end_of_filler(&characters, at) {
            if mark.is_some_and(is_sentence_end) {
                trim_trailing_blanks(&mut output);
                if ends_with_comma(&output) {
                    output.pop();
                    trim_trailing_blanks(&mut output);
                }
                if !output.is_empty() && !output.chars().last().is_some_and(is_sentence_end) {
                    output.extend(mark);
                }
            } else if characters[end..]
                .iter()
                .all(|character| is_js_space(*character))
            {
                trim_trailing_blanks(&mut output);
                if ends_with_comma(&output) {
                    output.pop();
                    trim_trailing_blanks(&mut output);
                }
            }
            at = end;
        } else {
            output.push(character);
            at += 1;
        }
    }
    tidied(&output)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn removes_the_fillers_of_every_language_and_of_its_own() {
        for (text, language, expected) in [
            ("Um, open uh the file", "en", "open the file"),
            ("Um, open uh the file", "en-US", "open the file"),
            // A word in Portuguese and in German.
            ("um arquivo, hmm", "pt", "um arquivo"),
            ("um acht, ähm. gut", "de", "um acht. gut"),
            (
                "Write hmm@example.com or um.ai or src/uh, uh, now",
                "en",
                "Write hmm@example.com or um.ai or src/uh, now",
            ),
            ("Push it to main, uh.", "en", "Push it to main."),
            ("Push it to main, uh", "en", "Push it to main"),
            (
                "Run the tests, uh. Then deploy it.",
                "en",
                "Run the tests. Then deploy it.",
            ),
            ("Done. Uh. Next one.", "en", "Done. Next one."),
            ("Deploy, uh?", "en", "Deploy?"),
            ("euh bonjour", "fr_FR", "bonjour"),
            ("Хм, да", "auto", "да"),
            ("umbrella uh_1 hm2", "en", "umbrella uh_1 hm2"),
            (
                "one uh\n  two  three \r\n four",
                "en",
                "one\ntwo three\r\nfour",
            ),
            ("a\u{a0}b", "en", "a\u{a0}b"),
        ] {
            let removed = remove_speech_filler_words(text, language, None);
            assert_eq!(removed, expected, "{text}");
        }
    }

    #[test]
    fn keeps_the_correction_cue() {
        let removed = |cue| remove_speech_filler_words("uh 42, Uh  no, 24 uhm", "en", Some(cue));
        assert_eq!(removed("uh no"), "42, Uh no, 24");
        assert_eq!(removed("uh"), "uh 42, Uh no, 24");
        assert_eq!(removed("  "), "42, no, 24");
        assert_eq!(removed("u.m"), "42, no, 24");
    }
}
