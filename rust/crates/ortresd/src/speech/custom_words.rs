//! `applySpeechAliases` and `speechRecognitionWords` of `apps/server/src/speech/customWords.ts`.
//! The fuzzy match in that file serves only recognition on the server's own computer.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

/// The most terms that cloud providers such as xAI take.
const MAX_RECOGNITION_WORDS: usize = 100;

/// An entry of `SpeechCustomWords`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomWord {
    pub term: String,
    pub aliases: Vec<String>,
}

/// JavaScript's `length`.
pub(super) fn utf16_length(text: &str) -> usize {
    text.encode_utf16().count()
}

fn only(mut mapped: impl Iterator<Item = char>, otherwise: char) -> char {
    match (mapped.next(), mapped.next()) {
        (Some(one), None) => one,
        _ => otherwise,
    }
}

/// Unicode's simple case folding, by which a regular expression with `iu` or `iv` compares.
pub(super) fn fold(character: char) -> char {
    // Its capital is `I`, yet it folds to nothing else.
    if character == 'ı' {
        return character;
    }
    let upper = only(character.to_uppercase(), character);
    only(upper.to_lowercase(), upper)
}

/// Whether the folded `pattern` stands in `text` from `at`.
pub(super) fn stands_at(text: &[char], at: usize, pattern: &[char]) -> bool {
    text.get(at..at + pattern.len())
        .is_some_and(|found| found.iter().zip(pattern).all(|(c, p)| fold(*c) == *p))
}

/// Chinese and Japanese are written without spaces, so a neighbor in one of their scripts still
/// ends a word.
fn is_word_character(character: char) -> bool {
    static WORD: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"^[[\p{L}\p{M}\p{N}\p{Pc}]--[\p{scx=Han}\p{scx=Hiragana}\p{scx=Katakana}]]$")
            .ok()
    });
    if character.is_ascii() {
        return character.is_ascii_alphanumeric() || character == '_';
    }
    let word = WORD.as_ref();
    word.is_some_and(|word| word.is_match(character.encode_utf8(&mut [0; 4])))
}

/// Rewrites aliases, and other cases of a term, to the term's own spelling.
pub fn apply_speech_aliases(text: &str, words: &[CustomWord]) -> String {
    let mut spellings: Vec<(&str, &str)> = Vec::new();
    for word in words {
        let term = word.term.as_str();
        spellings.push((term, term));
        spellings.extend(word.aliases.iter().map(|alias| (alias.as_str(), term)));
    }
    if spellings.is_empty() {
        return text.to_owned();
    }
    spellings.sort_by_key(|(spelling, _)| Reverse(utf16_length(spelling)));
    let terms: HashMap<String, &str> = spellings
        .iter()
        .map(|(spelling, term)| (spelling.to_lowercase(), *term))
        .collect();
    // By their first character, still the longest first.
    let mut patterns: HashMap<char, Vec<Vec<char>>> = HashMap::new();
    for (spelling, _) in &spellings {
        let pattern: Vec<char> = spelling.chars().map(fold).collect();
        if let Some(first) = pattern.first() {
            patterns.entry(*first).or_default().push(pattern);
        }
    }

    let characters: Vec<char> = text.chars().collect();
    let is_word_at = |at: usize| characters.get(at).copied().is_some_and(is_word_character);
    let mut output = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(character) = characters.get(at).copied() {
        let found = patterns.get(&fold(character)).and_then(|patterns| {
            if at > 0 && is_word_at(at - 1) {
                return None;
            }
            let fits = |pattern: &&Vec<char>| {
                stands_at(&characters, at, pattern) && !is_word_at(at + pattern.len())
            };
            patterns.iter().find(fits).map(Vec::len)
        });
        let Some(length) = found else {
            output.push(character);
            at += 1;
            continue;
        };
        let spoken: String = characters[at..at + length].iter().collect();
        let term = terms.get(&spoken.to_lowercase()).copied();
        output.push_str(term.unwrap_or(&spoken));
        at += length;
    }
    output
}

/// Hints first, so that they survive the cap.
pub fn speech_recognition_words<'a>(hints: &'a [String], words: &'a [CustomWord]) -> Vec<&'a str> {
    let hints = hints.iter().map(String::as_str);
    hints
        .chain(words.iter().map(|word| word.term.as_str()))
        .take(MAX_RECOGNITION_WORDS)
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn word(term: &str, aliases: &[&str]) -> CustomWord {
        CustomWord {
            term: term.to_owned(),
            aliases: aliases.iter().map(|alias| (*alias).to_owned()).collect(),
        }
    }

    #[test]
    fn rewrites_whole_words_whatever_their_case() {
        let words = [
            word("Ortres", &["or tress", "or tress code"]),
            word("C#", &["see sharp"]),
            word("Größe", &["groesse"]),
        ];
        for (text, expected) in [
            ("open or tress now", "open Ortres now"),
            // The longest spelling wins.
            ("Or Tress Code, please", "Ortres, please"),
            ("ORTRES's page", "Ortres's page"),
            // Part of a longer word is left alone.
            ("for tress and ortresses", "for tress and ortresses"),
            ("ortres_1 ortres", "ortres_1 Ortres"),
            ("see sharp, c#", "C#, C#"),
            ("GRÖßE", "Größe"),
            ("nothing here", "nothing here"),
        ] {
            assert_eq!(apply_speech_aliases(text, &words), expected, "{text}");
        }
        assert_eq!(apply_speech_aliases("as it is", &[]), "as it is");
    }

    #[test]
    fn a_script_without_spaces_ends_a_word() {
        let words = [word("東京", &["とうきょう"]), word("Ortres", &[])];
        assert_eq!(
            apply_speech_aliases("今日とうきょうでortresを", &words),
            "今日東京でOrtresを"
        );
        // A combining mark still belongs to its word.
        assert_eq!(
            apply_speech_aliases("ortres\u{301}", &words),
            "ortres\u{301}"
        );
    }

    #[test]
    fn hints_come_before_the_terms_and_count_for_the_cap() {
        let words: Vec<_> = (0..100).map(|at| word(&format!("word{at}"), &[])).collect();
        let hints = ["Server".to_owned()];
        let sent = speech_recognition_words(&hints, &words);
        assert_eq!(sent.len(), 100);
        assert_eq!((sent[0], sent[1], sent[99]), ("Server", "word0", "word98"));
    }

    #[test]
    fn folds_as_a_regular_expression_does() {
        for (character, folded) in [
            ('A', 'a'),
            ('ſ', 's'),
            ('ς', 'σ'),
            ('\u{212a}', 'k'),
            ('ẞ', 'ß'),
            ('ı', 'ı'),
            ('İ', 'İ'),
        ] {
            assert_eq!(fold(character), folded, "{character}");
        }
    }
}
