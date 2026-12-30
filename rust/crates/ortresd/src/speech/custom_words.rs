//! `apps/server/src/speech/customWords.ts`: the spelling a transcript has for the user's own words.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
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
    rewrite_spellings(text, words, str::to_owned)
}

/// `makeSpeechTextCorrector`: also rewrites what only sounds or looks like one of `terms`.
pub fn correct_speech_text(text: &str, terms: &[&str], words: &[CustomWord]) -> String {
    let keys = word_keys(terms);
    rewrite_spellings(text, words, |between| rewrite_similar(between, &keys))
}

/// `between` rewrites what lies between two spellings of `words`.
fn rewrite_spellings(text: &str, words: &[CustomWord], between: impl Fn(&str) -> String) -> String {
    let mut spellings: Vec<(&str, &str)> = Vec::new();
    for word in words {
        let term = word.term.as_str();
        spellings.push((term, term));
        spellings.extend(word.aliases.iter().map(|alias| (alias.as_str(), term)));
    }
    if spellings.is_empty() {
        return between(text);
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
    let mut skipped = String::new();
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
            skipped.push(character);
            at += 1;
            continue;
        };
        output.push_str(&between(&std::mem::take(&mut skipped)));
        let spoken: String = characters[at..at + length].iter().collect();
        let term = terms.get(&spoken.to_lowercase()).copied();
        output.push_str(term.unwrap_or(&spoken));
        at += length;
    }
    output.push_str(&between(&skipped));
    output
}

/// A term as [`rewrite_similar`] compares it.
struct WordKey<'a> {
    word: &'a str,
    key: String,
}

fn pattern(source: &str) -> Option<Regex> {
    Regex::new(source).ok()
}

fn match_key(value: &str) -> String {
    static KEPT: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"[\p{L}\p{N}]+"));
    let kept = KEPT.iter().flat_map(|kept| kept.find_iter(value));
    kept.map(|found| found.as_str())
        .collect::<String>()
        .to_lowercase()
}

fn is_ascii_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn word_keys<'a>(terms: &[&'a str]) -> Vec<WordKey<'a>> {
    let mut keys: Vec<WordKey<'a>> = Vec::new();
    for &word in terms {
        let mut sources = vec![word.to_owned()];
        if word.contains('&') {
            sources.push(word.replace('&', " and "));
        }
        let mut of_word: Vec<String> = Vec::new();
        for source in sources {
            let key = match_key(&source);
            let spoken: String = source.split_whitespace().collect();
            // A term that loses its symbols to one letter (C# -> c) would claim every standalone
            // letter.
            let lost_symbols = key != spoken.to_lowercase();
            let is_one_letter = utf16_length(&key) < 2 && lost_symbols;
            if !is_one_letter && is_ascii_key(&key) && !of_word.contains(&key) {
                of_word.push(key);
            }
        }
        keys.extend(of_word.into_iter().map(|key| WordKey { word, key }));
    }
    keys
}

/// Of an ASCII `value`.
fn soundex(value: &str) -> String {
    let code = |character: char| match character {
        'B' | 'F' | 'P' | 'V' => '1',
        'C' | 'G' | 'J' | 'K' | 'Q' | 'S' | 'X' | 'Z' => '2',
        'D' | 'T' => '3',
        'L' => '4',
        'M' | 'N' => '5',
        'R' => '6',
        _ => '0',
    };
    let mut characters = value
        .chars()
        .map(|character| character.to_ascii_uppercase());
    let Some(first) = characters.next() else {
        return String::new();
    };
    let mut result = String::from(first);
    let mut previous = code(first);
    for character in characters {
        let next = code(character);
        if next != '0' && next != previous {
            result.push(next);
        }
        previous = next;
    }
    result.push_str("000");
    result.truncate(4);
    result
}

/// Of ASCII texts.
fn edit_distance(left: &str, right: &str) -> usize {
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    for (row, of_left) in left.bytes().enumerate() {
        let mut last = row + 1;
        let mut current = vec![last];
        for (above, of_right) in previous.windows(2).zip(right.bytes()) {
            let replaced = above[0] + usize::from(of_left != of_right);
            last = replaced.min(above[1] + 1).min(last + 1);
            current.push(last);
        }
        previous = current;
    }
    previous.last().copied().unwrap_or_default()
}

fn preserve_case(original: &str, replacement: &str) -> String {
    static LETTER: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"\p{L}"));
    let letters = LETTER.iter().flat_map(|letter| letter.find_iter(original));
    let is_upper = |letter: &str| letter == letter.to_uppercase();
    let letters: Vec<bool> = letters.map(|letter| is_upper(letter.as_str())).collect();
    if !letters.is_empty() && letters.iter().all(|is_upper| *is_upper) {
        return replacement.to_uppercase();
    }
    let mut characters = replacement.chars();
    match (letters.first(), characters.next()) {
        (Some(true), Some(first)) => first.to_uppercase().chain(characters).collect(),
        _ => replacement.to_owned(),
    }
}

struct Similar<'a> {
    word: &'a str,
    score: f64,
    suffix: String,
    /// How many tokens it stands for.
    count: usize,
}

fn possessive(value: &str) -> &str {
    static ENDING: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"(?i)['’]s$"));
    let found = ENDING.as_ref().and_then(|ending| ending.find(value));
    found.map_or("", |found| found.as_str())
}

fn inner_possessives(value: &str) -> usize {
    static INNER: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"(?i)['’]s\s"));
    INNER
        .iter()
        .map(|inner| inner.find_iter(value).count())
        .sum()
}

fn best_match<'a>(phrase: &str, keys: &[WordKey<'a>], count: usize) -> Option<Similar<'a>> {
    const THRESHOLD: f64 = 0.18;
    let key = match_key(phrase);
    let suffix = possessive(phrase);
    let stem = if suffix.is_empty() {
        key.as_str()
    } else {
        key.strip_suffix('s').unwrap_or(&key)
    };
    if !is_ascii_key(stem) || stem.len() > 50 {
        return None;
    }
    let inner = inner_possessives(phrase);
    let is_phonetic = |key: &str| key.bytes().all(|byte| byte.is_ascii_alphabetic());
    let mut best: Option<Similar<'a>> = None;
    for custom in keys {
        if inner > 0 && inner > inner_possessives(custom.word) {
            continue;
        }
        let keeps_suffix = !suffix.is_empty() && possessive(custom.word).is_empty();
        let candidate = if keeps_suffix { stem } else { &key };
        let (left, right) = (candidate.len(), custom.key.len());
        if left.min(right) < 4 && candidate != custom.key {
            continue;
        }
        let longest = left.max(right) as f64;
        if left.abs_diff(right) as f64 > (longest * 0.25).max(2.0) {
            continue;
        }
        let distance = edit_distance(candidate, &custom.key) as f64 / longest;
        let sounds_alike = is_phonetic(candidate)
            && is_phonetic(&custom.key)
            && soundex(candidate) == soundex(&custom.key);
        let score = if sounds_alike {
            distance * 0.3
        } else {
            distance
        };
        if score < THRESHOLD && best.as_ref().is_none_or(|best| score < best.score) {
            best = Some(Similar {
                word: custom.word,
                score,
                suffix: if keeps_suffix { suffix } else { "" }.to_owned(),
                count,
            });
        }
    }
    best
}

fn rewrite_similar(text: &str, keys: &[WordKey<'_>]) -> String {
    const UNSPACED: &str = r"\p{scx=Han}\p{scx=Hiragana}\p{scx=Katakana}";
    static TOKEN: LazyLock<Option<Regex>> = LazyLock::new(|| {
        let letter = format!(r"[[\p{{L}}\p{{M}}\p{{N}}]--[{UNSPACED}]]");
        pattern(&format!(r"{letter}(?:[^\s{UNSPACED}]*{letter})?"))
    });
    static WORD: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"^[\p{L}\p{M}\p{N}'’-]+$"));
    // Only horizontal whitespace can join words.
    static GAP: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"^[\t\p{Zs}]+$"));
    let (Some(token), Some(word), Some(gap)) = (&*TOKEN, &*WORD, &*GAP) else {
        return text.to_owned();
    };
    if keys.is_empty() {
        return text.to_owned();
    }
    let tokens = token.find_iter(text);
    let tokens: Vec<_> = tokens
        .filter(|found| word.is_match(found.as_str()))
        .collect();
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    let mut index = 0;
    while let Some(first) = tokens.get(index) {
        let mut best: Option<Similar<'_>> = None;
        for count in (1..=4.min(tokens.len() - index)).rev() {
            let phrase = &tokens[index..index + count];
            let is_joined =
                |pair: &[regex::Match<'_>]| gap.is_match(&text[pair[0].end()..pair[1].start()]);
            if !phrase.windows(2).all(is_joined) {
                continue;
            }
            let end = phrase.last().map_or(first.end(), regex::Match::end);
            // Of two that fit as well, the one of fewer tokens.
            if let Some(found) = best_match(&text[first.start()..end], keys, count)
                && best.as_ref().is_none_or(|best| found.score <= best.score)
            {
                best = Some(found);
            }
        }
        let Some(best) = best else {
            index += 1;
            continue;
        };
        output.push_str(&text[cursor..first.start()]);
        output.push_str(&preserve_case(first.as_str(), best.word));
        output.push_str(&best.suffix);
        index += best.count;
        cursor = tokens[index - 1].end();
    }
    output.push_str(&text[cursor..]);
    output
}

/// `normalizeSpeechCustomWords`: each spelling once, with single spaces.
pub fn normalize_custom_words(words: &[CustomWord]) -> Vec<CustomWord> {
    let mut seen = HashSet::new();
    let mut take = |spelling: &str| {
        let spelling = spelling.split_whitespace().collect::<Vec<_>>().join(" ");
        let fits = (1..=50).contains(&utf16_length(&spelling));
        (fits && seen.insert(spelling.to_lowercase())).then_some(spelling)
    };
    let mut normalized = Vec::new();
    for word in words {
        let Some(term) = take(&word.term) else {
            continue;
        };
        let mut aliases: Vec<String> = word
            .aliases
            .iter()
            .filter_map(|alias| take(alias))
            .collect();
        aliases.truncate(8);
        normalized.push(CustomWord { term, aliases });
    }
    normalized.truncate(100);
    normalized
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
    fn corrects_what_sounds_or_looks_like_a_term() {
        let words = [
            word("AI", &["ay eye"]),
            word("Bob", &["Robert"]),
            word("Roberts", &[]),
            word("O'Reilly", &["\"the publisher\""]),
            word("GitHub", &[]),
            word("McDonald’s", &[]),
            word("King’s Cross", &[]),
            word("C#", &[]),
            word("React", &["瑞安特"]),
            word("Kubernetes", &[]),
        ];
        let words = normalize_custom_words(&words);
        let terms: Vec<&str> = words.iter().map(|word| word.term.as_str()).collect();
        let spoken = "a test with a i and ay eye. Robert, Roberts. \"the publisher\" and the publisher. (git hub), git (hub). \
                      git hub's API, git hub’s API, git’s hub, mac donald's menu, king's cross. vitamin c and plan c. \
                      我用github和瑞安特，部署到kubernetis上。Robert用git hub。githubで管理する。";
        let expected = "a test with AI and AI. Bob, Roberts. O'Reilly and the publisher. (GitHub), git (hub). \
                        GitHub's API, GitHub’s API, git’s hub, McDonald’s menu, King’s Cross. vitamin c and plan c. \
                        我用GitHub和React，部署到Kubernetes上。Bob用GitHub。GitHubで管理する。";
        assert_eq!(correct_speech_text(spoken, &terms, &words), expected);
        // A model that knew the terms leaves only the aliases to rewrite.
        assert_eq!(
            correct_speech_text("git hub and Robert", &[], &words),
            "git hub and Bob"
        );
    }

    #[test]
    fn keeps_each_spelling_once() {
        let words = [
            word("  Git   Hub ", &["git hub", "gh", "gh"]),
            word("GH", &[]),
            word(&"a".repeat(51), &[]),
        ];
        assert_eq!(normalize_custom_words(&words), [word("Git Hub", &["gh"])]);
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
