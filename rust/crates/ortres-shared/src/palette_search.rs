//! Shared ranking that keeps command palettes and MCP thread search consistent across surfaces,
//! ported from `packages/shared/src/paletteSearch.ts` and `packages/shared/src/paletteSearchCopy.ts`.
//!
//! Offsets are UTF-16 code units, as in the TypeScript, so ranges line up with the text clients
//! highlight. Unicode properties (`\p{L}`, `\p{Ll}`, `\p{Lu}`, `\p{M}`, `\p{N}`, `\p{So}`) come from
//! `icu_properties` and normalization from `icu_normalizer`, the ICU4X crates behind
//! `icu_collator`, which this crate already uses.
//!
//! The TypeScript keeps module-level caches (folded fields, the last query's tokens, each
//! subject's field list); they only save work between keystrokes, so this port recomputes.

use std::cmp::Ordering;

use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use icu_properties::CodePointMapData;
use icu_properties::props::GeneralCategory;

use crate::js_text::{is_js_space, js_trim, locale_compare};

/// `WORKTREE_BRANCH_PREFIX` in `packages/shared/src/git.ts`.
const WORKTREE_BRANCH_PREFIX: &str = "ortres";

// ---------------------------------------------------------------------------------------------
// Character classes. A `Cp` is one JavaScript "character": a code point from `Array.from`, or a
// UTF-16 unit from `text[index]`; `None` is the empty string. Lone surrogates match no class.

type Cp = Option<u32>;

fn category(character: char) -> GeneralCategory {
    CodePointMapData::<GeneralCategory>::new().get(character)
}

fn is_letter(character: char) -> bool {
    matches!(
        category(character),
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
    )
}

fn is_lowercase_letter(character: char) -> bool {
    category(character) == GeneralCategory::LowercaseLetter
}

fn is_uppercase_letter(character: char) -> bool {
    category(character) == GeneralCategory::UppercaseLetter
}

fn is_number(character: char) -> bool {
    matches!(
        category(character),
        GeneralCategory::DecimalNumber
            | GeneralCategory::LetterNumber
            | GeneralCategory::OtherNumber
    )
}

fn is_mark(character: char) -> bool {
    matches!(
        category(character),
        GeneralCategory::NonspacingMark
            | GeneralCategory::SpacingMark
            | GeneralCategory::EnclosingMark
    )
}

fn is_alphanumeric(character: char) -> bool {
    is_letter(character) || is_number(character)
}

// Emoji and other symbols can be searched for, so they start words too.
fn is_symbol(character: char) -> bool {
    category(character) == GeneralCategory::OtherSymbol
}

fn cp_is(cp: Cp, test: fn(char) -> bool) -> bool {
    cp.and_then(char::from_u32).is_some_and(test)
}

fn unit_at(text: &[u16], index: usize) -> Cp {
    text.get(index).map(|unit| u32::from(*unit))
}

fn unit_before(text: &[u16], index: usize, back: usize) -> Cp {
    index.checked_sub(back).and_then(|at| unit_at(text, at))
}

fn unit_is(text: &[u16], index: usize, test: fn(char) -> bool) -> bool {
    cp_is(unit_at(text, index), test)
}

fn is_apostrophe(cp: Cp) -> bool {
    matches!(cp, Some(0x27 | 0x2019))
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn string_from_units(text: &[u16]) -> String {
    String::from_utf16_lossy(text)
}

/// `haystack.indexOf(needle, from)` for a non-empty needle.
fn find_from(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() || needle.len() > haystack.len() - from {
        return None;
    }
    (from..=haystack.len() - needle.len()).find(|&index| haystack[index..].starts_with(needle))
}

fn contains_units(haystack: &[u16], needle: &[u16]) -> bool {
    needle.is_empty() || find_from(haystack, needle, 0).is_some()
}

/// `/[\u0080-\uffff]/`, which also matches each half of a surrogate pair.
fn has_non_ascii(text: &str) -> bool {
    !text.is_ascii()
}

fn split_whitespace_runs(text: &str) -> impl Iterator<Item = &str> {
    text.split(is_js_space).filter(|token| !token.is_empty())
}

pub fn nfc(text: &str) -> String {
    ComposingNormalizerBorrowed::new_nfc()
        .normalize(text)
        .into_owned()
}

fn remove_marks(text: &str) -> String {
    text.chars()
        .filter(|character| !is_mark(*character))
        .collect()
}

fn is_cjk_code(code: u32) -> bool {
    (0x3040..=0x30ff).contains(&code)
        || (0x3400..=0x4dbf).contains(&code)
        || (0x4e00..=0x9fff).contains(&code)
        || (0xf900..=0xfaff).contains(&code)
}

// Two Chinese, Japanese, or Korean characters already make a common word.
fn has_cjk_word(token: &str) -> bool {
    token.chars().any(|character| {
        let code = u32::from(character);
        is_cjk_code(code) || (0xac00..=0xd7af).contains(&code)
    })
}

// ---------------------------------------------------------------------------------------------
// Folding and word starts.

#[derive(Debug, Clone)]
struct SearchField {
    /// Case- and accent-folded text, one UTF-16 unit per source unit.
    text: Vec<u16>,
    /// 1 where a word starts in `text`.
    word_starts: Vec<u8>,
}

impl SearchField {
    fn starts_at(&self, index: usize) -> bool {
        self.word_starts.get(index) == Some(&1)
    }
}

/// A matched stretch of text, in UTF-16 units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchRange {
    pub start: usize,
    pub end: usize,
}

fn fold_character(character: char) -> String {
    // A typed straight apostrophe finds a curly one: iOS keyboards type "’".
    let mut buffer = [0; 4];
    let decomposed =
        DecomposingNormalizerBorrowed::new_nfkd().normalize(character.encode_utf8(&mut buffer));
    let lowered = remove_marks(&decomposed)
        .to_lowercase()
        .replacen('ς', "σ", 1);
    match lowered.find(['\u{2018}', '\u{2019}']) {
        Some(at) => {
            let mut replaced = lowered;
            replaced.replace_range(at..at + 3, "'");
            replaced
        }
        None => lowered,
    }
}

/// `text` with case and accents folded one UTF-16 unit at a time, so offsets and word starts
/// still read from `text` and highlights need no mapping. A letter that folds to more or less
/// than one unit ("ß", "ﬁ") stays as it is.
fn fold_in_place(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for character in text.chars() {
        // Astral characters are surrogate pairs, which the TypeScript leaves alone here.
        if (0x80..=0xffff).contains(&u32::from(character)) {
            let candidate = fold_character(character);
            if utf16_len(&candidate) == 1 {
                folded.push_str(&candidate);
                continue;
            }
        }
        folded.push(character);
    }
    folded.to_lowercase()
}

/// Whether `character` starts a word after `previous` and `before_previous` (`None` at the
/// start): after a non-letter, at a camelCase or digit boundary, or at any Chinese or Japanese
/// character. The one rule for titles and messages.
fn is_word_start(before_previous: Cp, previous: Cp, character: u32, next: Cp) -> bool {
    let current = Some(character);
    // "Julius’s": a possessive or contraction does not start a word.
    let after_apostrophe = is_apostrophe(previous) && cp_is(before_previous, is_alphanumeric);
    (cp_is(current, is_alphanumeric) || cp_is(current, is_symbol))
        && !after_apostrophe
        && (previous.is_none()
            || !cp_is(previous, is_alphanumeric)
            || (cp_is(previous, is_lowercase_letter) && cp_is(current, is_uppercase_letter))
            // The last capital of an acronym starts the next word: "JSONSchema".
            || (cp_is(previous, is_uppercase_letter)
                && cp_is(current, is_uppercase_letter)
                && cp_is(next, is_lowercase_letter))
            || cp_is(previous, is_number) != cp_is(current, is_number)
            || is_cjk_code(character))
}

fn fold_search_field(source: &str) -> SearchField {
    let characters: Vec<u32> = source.chars().map(u32::from).collect();
    let mut word_starts = vec![0; utf16_len(source)];
    let at = |position: Option<usize>| position.and_then(|index| characters.get(index).copied());
    let mut index = 0;
    for (position, character) in characters.iter().enumerate() {
        if is_word_start(
            at(position.checked_sub(2)),
            at(position.checked_sub(1)),
            *character,
            at(Some(position + 1)),
        ) {
            word_starts[index] = 1;
        }
        index += if *character > 0xffff { 2 } else { 1 };
    }
    SearchField {
        text: units(&fold_in_place(source)),
        word_starts,
    }
}

fn is_wrapping_quote(character: char) -> bool {
    matches!(
        character,
        '"' | '\'' | '`' | '\u{201C}' | '\u{201D}' | '\u{2018}' | '\u{2019}'
    )
}

/// `text.replace(/^\s*["'`“”‘’]+|["'`“”‘’]+\s*$/g, "")`: quotes around a pasted query.
fn strip_wrapping_quotes(text: &str) -> &str {
    let after_space = text.trim_start_matches(is_js_space);
    let after_quotes = after_space.trim_start_matches(is_wrapping_quote);
    let rest = if after_quotes.len() < after_space.len() {
        after_quotes
    } else {
        text
    };
    let before_space = rest.trim_end_matches(is_js_space);
    let before_quotes = before_space.trim_end_matches(is_wrapping_quote);
    if before_quotes.len() < before_space.len() {
        before_quotes
    } else {
        rest
    }
}

/// Folded, whitespace-collapsed query; empty when there is nothing to match.
pub fn fold_search_query(query: &str) -> String {
    let folded = fold_in_place(&nfc(strip_wrapping_quotes(query)));
    split_whitespace_runs(&folded).collect::<Vec<_>>().join(" ")
}

fn word_end(field: &SearchField, index: usize) -> usize {
    let mut end = index + 1;
    while end < field.text.len()
        && !field.starts_at(end)
        && unit_is(&field.text, end, is_alphanumeric)
    {
        end += 1;
    }
    end
}

fn tail(text: &[u16], from: usize) -> &[u16] {
    text.get(from..).unwrap_or(&[])
}

// One substitution, insertion, deletion, or swap of neighbours; with `swap_only`, only a swap.
fn within_one_edit(left: &[u16], right: &[u16], swap_only: bool) -> bool {
    if left.len().abs_diff(right.len()) > if swap_only { 0 } else { 1 } {
        return false;
    }
    let mut index = 0;
    while index < left.len() && index < right.len() && left[index] == right[index] {
        index += 1;
    }
    let rest_left = tail(left, index);
    let rest_right = tail(right, index);
    let swapped = rest_left.len() > 1
        && rest_left.first() == rest_right.get(1)
        && rest_left.get(1) == rest_right.first()
        && tail(rest_left, 2) == tail(rest_right, 2);
    if swap_only {
        return swapped;
    }
    swapped
        || rest_left == rest_right
        || tail(rest_left, 1) == tail(rest_right, 1)
        || tail(rest_left, 1) == rest_right
        || rest_left == tail(rest_right, 1)
}

const WHOLE_WORD: f64 = 1.0;
// The bonus for a field equal to the whole query lifts a whole word to this.
const WHOLE_NAME: f64 = 1.5;
const MID_WORD: f64 = 0.3;
const TYPO: f64 = 0.45;
// Whole words typed together are exact, so they rank with typos and above mid-word hits, though
// below a match at a word start.
const JOINED_WORDS: f64 = 0.6;

#[derive(Debug, Clone)]
struct TokenMatch {
    score: f64,
    start: usize,
    end: usize,
    /// Separate ranges, for words typed together.
    letters: Option<Vec<SearchRange>>,
}

/// Mid-word hits need four or more characters and `mid_word`, so "del" does not find "model".
/// Typos preserve the first letter except for swaps; short tokens allow fewer edits to limit
/// noise. Numbers never match with a typo because different pull request numbers must stay
/// distinct.
fn match_token(
    field: &SearchField,
    token: &[u16],
    typos: bool,
    is_primary: bool,
    mid_word: bool,
) -> Option<TokenMatch> {
    let first_unit = *token.first()?;
    let text = &field.text;
    let mut best: Option<TokenMatch> = None;
    // A token that opens with punctuation (".ts") brings its own boundary, as in messages.
    let own_boundary = !cp_is(Some(u32::from(first_unit)), is_alphanumeric)
        && !cp_is(Some(u32::from(first_unit)), is_symbol);
    let mut found = find_from(text, token, 0);
    while let Some(index) = found {
        if field.starts_at(index) || own_boundary {
            // Whole when the match ends where a word ends: "t3c" is a prefix of "t3code", ".ts"
            // whole in "index.ts" but a prefix in "parser.tsx".
            let end = index + token.len();
            let whole =
                end >= text.len() || field.starts_at(end) || !unit_is(text, end, is_alphanumeric);
            let mut run_end = end;
            while run_end < text.len() && unit_is(text, run_end, is_alphanumeric) {
                run_end += 1;
            }
            let score = if whole {
                WHOLE_WORD
            } else {
                0.7 + (0.2 * token.len() as f64) / ((run_end - index) as f64)
            };
            if best.as_ref().is_none_or(|current| score > current.score) {
                best = Some(TokenMatch {
                    score,
                    start: index,
                    end,
                    letters: None,
                });
            }
            if score == WHOLE_WORD {
                return best;
            }
        } else if mid_word && token.len() >= 4 && best.is_none() {
            best = Some(TokenMatch {
                score: MID_WORD,
                start: index,
                end: index + token.len(),
                letters: None,
            });
        }
        found = find_from(text, token, index + 1);
    }
    let best_score = best.as_ref().map(|current| current.score);
    // Joined words are exact, so they count without the typo pass: a strong match elsewhere
    // must not hide "VS Code" for "vscode".
    if best_score.is_none_or(|score| score <= MID_WORD)
        && is_primary
        && let Some(joined) = match_joined_words(field, token)
    {
        return Some(joined);
    }
    if best_score.is_some_and(|score| score > MID_WORD) || !typos || token.len() < 3 {
        return best;
    }
    // Numbers skip typos to keep pull requests distinct. Words with digits ("t3code") do not.
    let has_letter =
        char::decode_utf16(token.iter().copied()).any(|character| character.is_ok_and(is_letter));
    if !has_letter {
        return best;
    }
    for index in 0..text.len() {
        if !field.starts_at(index) {
            continue;
        }
        // People rarely mistype the first letter, so a typo keeps it, unless it swaps the first
        // two of a longer word ("ing" is not "nig…").
        let first = text[index];
        let first_letter_kept = first == token[0]
            || (token.len() > 3
                && Some(&first) == token.get(1)
                && text.get(index + 1) == Some(&token[0]));
        if !first_letter_kept {
            continue;
        }
        // The whole run, across camelCase joins: "githbu" is "GitHub".
        let mut run_end = index + 1;
        while run_end < text.len() && unit_is(text, run_end, is_alphanumeric) {
            run_end += 1;
        }
        let word = &text[index..run_end];
        // Short tokens forgive a swapped pair or one missing letter ("srv" for "serv…"); any other
        // edit of a three- or four-letter word matches too much ("cron" would find every "con…").
        let short = token.len() <= 4;
        // The same length first, so "githbu" highlights all of "GitHub".
        let lengths: &[usize] = if short {
            &[token.len(), token.len() + 1]
        } else {
            &[token.len(), token.len() - 1, token.len() + 1]
        };
        for &length in lengths {
            if length > word.len() {
                continue;
            }
            if within_one_edit(token, &word[..length], short && length == token.len()) {
                return Some(TokenMatch {
                    score: TYPO,
                    start: index,
                    end: index + length,
                    letters: None,
                });
            }
        }
    }
    best
}

/// Short words followed by a short prefix are noise inside a title ("inth" in "in thread").
/// Allow them at its start ("t3co"), before three letters ("gomod"), or a whole word ("vscode").
fn match_joined_words(field: &SearchField, token: &[u16]) -> Option<TokenMatch> {
    let text = &field.text;
    let first = token.first()?;
    let first_word_start = field.word_starts.iter().position(|start| *start == 1);
    let mut candidate = text.iter().position(|unit| unit == first);
    while let Some(start) = candidate {
        candidate = text
            .get(start + 1..)
            .and_then(|rest| rest.iter().position(|unit| unit == first))
            .map(|offset| start + 1 + offset);
        if !field.starts_at(start) {
            continue;
        }
        let mut runs: Vec<SearchRange> = Vec::new();
        let mut at = start;
        let mut rest = token;
        while !rest.is_empty() && at < text.len() {
            let end = word_end(field, at);
            if rest.len() <= end - at && text[at..].starts_with(rest) {
                runs.push(SearchRange {
                    start: at,
                    end: at + rest.len(),
                });
                rest = &[];
            } else if rest.starts_with(&text[at..end.min(text.len())]) {
                runs.push(SearchRange { start: at, end });
                rest = &rest[(end - at).min(rest.len())..];
                at = end;
                while at < text.len() && !field.starts_at(at) {
                    at += 1;
                }
            } else {
                break;
            }
        }
        let Some(last) = runs.last().copied() else {
            continue;
        };
        if !rest.is_empty() || runs.len() < 2 {
            continue;
        }
        if last.end == word_end(field, last.start)
            || last.end - last.start >= 3
            || Some(start) == first_word_start
            || runs[..runs.len() - 1]
                .iter()
                .all(|run| run.end - run.start >= 3)
        {
            return Some(TokenMatch {
                score: JOINED_WORDS,
                start,
                end: last.end,
                letters: Some(runs),
            });
        }
    }
    None
}

#[derive(Debug, Clone, Copy, Default)]
struct WeightedSearchField<'a> {
    value: &'a str,
    weight: f64,
    /// Only a whole-word match counts, as for a short query against keywords.
    whole_words: bool,
    /// Only a match at a word start counts, without typos: hidden keywords that matched loosely
    /// would list results the user cannot see why for.
    keyword: bool,
    /// Where the thread lives (project, environment): it helps a match, but a word start there
    /// does not make the match strong, so it never turns off joined words or typos for titles.
    context: bool,
    /// A token of four or more letters may match inside a word here. Only thread titles allow
    /// it: inside a command name or a branch it reads as junk ("arch" in "Search").
    mid_word: bool,
}

impl<'a> WeightedSearchField<'a> {
    fn new(value: &'a str, weight: f64) -> Self {
        Self {
            value,
            weight,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct SearchFieldsMatch {
    /// Roughly 0.3 (inside a word) to 1.5 (exact title).
    quality: f64,
    /// Every non-filler token has three or more characters and matched a whole word at full
    /// weight, before phrase bonuses. Optional filler words don't count either way.
    whole_words: bool,
    /// Every token matched at a word start, without a typo.
    strong: bool,
    /// Source ranges matched in the first field, for highlighting.
    primary_ranges: Vec<SearchRange>,
}

const FILLER_WORDS: [&str; 10] = [
    "a", "an", "and", "for", "in", "of", "on", "the", "to", "with",
];

fn is_filler(token: &str) -> bool {
    FILLER_WORDS.contains(&token)
}

// Sorted, with overlapping ranges joined.
fn merge_ranges(ranges: &[SearchRange]) -> Vec<SearchRange> {
    let mut sorted = ranges.to_vec();
    sorted.sort_by_key(|range| range.start);
    let mut merged: Vec<SearchRange> = Vec::new();
    for range in sorted {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

// The start of a picked query counts from three letters: "n" is too little to go on.
const PICK_PREFIX_MIN_LENGTH: usize = 3;

/// Every query token must match some field. Quality is the mean of each token's best weighted
/// match, plus a bonus when the first field holds the whole query as a phrase or equals it.
fn match_search_fields(
    normalized_query: &str,
    fields: &[WeightedSearchField<'_>],
    typos: bool,
) -> Option<SearchFieldsMatch> {
    if normalized_query.is_empty() {
        return None;
    }
    // Equal values share one folded field in the TypeScript's cache, so "the primary field" is
    // any field whose value equals the first one's.
    let primary_value = fields
        .first()
        .map(|field| field.value)
        .filter(|value| !value.is_empty());
    let prepared: Vec<Option<SearchField>> = fields
        .iter()
        .map(|field| (!field.value.is_empty()).then(|| fold_search_field(field.value)))
        .collect();
    // An empty token would match everywhere.
    let tokens: Vec<&str> = normalized_query
        .split(' ')
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    // A phrase-style query ("fix the sidebar") carries filler words a name may leave out; they
    // count where they match but are not required.
    let filler_optional = tokens.iter().any(|token| !is_filler(token));
    let mut primary_ranges: Vec<SearchRange> = Vec::new();
    let mut total = 0.0;
    let mut counted = 0usize;
    let mut not_whole = false;
    let mut strong = true;
    for token in &tokens {
        let token_units = units(token);
        let mut best = 0.0;
        let mut best_primary: Option<TokenMatch> = None;
        let mut at_word_start = false;
        for (weighted, field) in fields.iter().zip(&prepared) {
            let Some(field) = field else {
                continue;
            };
            let is_primary = primary_value == Some(weighted.value);
            if best >= weighted.weight && !is_primary && at_word_start {
                continue;
            }
            let field_typos = typos && !weighted.keyword;
            // Joined words only count in the name.
            let Some(found) = match_token(
                field,
                &token_units,
                field_typos,
                is_primary,
                weighted.mid_word,
            ) else {
                continue;
            };
            let minimum = if weighted.whole_words {
                WHOLE_WORD
            } else if weighted.keyword {
                0.7
            } else {
                0.0
            };
            if found.score < minimum {
                continue;
            }
            if found.score >= 0.7 && !weighted.context {
                at_word_start = true;
            }
            if found.score * weighted.weight > best {
                best = found.score * weighted.weight;
            }
            if is_primary {
                best_primary = Some(found);
            }
        }
        if best == 0.0 {
            if filler_optional && is_filler(token) {
                continue;
            }
            return None;
        }
        strong &= at_word_start;
        if let Some(found) = best_primary {
            match found.letters {
                Some(letters) => primary_ranges.extend(letters),
                None => primary_ranges.push(SearchRange {
                    start: found.start,
                    end: found.end,
                }),
            }
        }
        total += best;
        counted += 1;
        // Optional filler never decides the whole-word tier; a query of only filler never earns
        // it.
        if is_filler(token) {
            not_whole |= !filler_optional;
        } else {
            not_whole |= token_units.len() < PICK_PREFIX_MIN_LENGTH || best < WHOLE_WORD;
        }
    }
    let mut quality = total / counted as f64;
    if let Some(Some(primary)) = primary_value.and(prepared.first()) {
        let query = units(normalized_query);
        if primary.text == query {
            quality += WHOLE_NAME - WHOLE_WORD;
        } else if tokens.len() > 1 && contains_units(&primary.text, &query) {
            quality += 0.25;
        }
    }
    Some(SearchFieldsMatch {
        quality,
        whole_words: !not_whole,
        strong,
        primary_ranges: merge_ranges(&primary_ranges),
    })
}

// ---------------------------------------------------------------------------------------------
// Messages.

// A two-letter Latin substring of a message is noise rather than a match.
const MESSAGE_TOKEN_MIN_LENGTH: usize = 3;

/// The words of a message query; see `message_search_tokens`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSearchTokens {
    /// Every one must match.
    pub long: Vec<String>,
    /// Too short to search; they only narrow hits.
    pub short: Vec<String>,
    /// Every token, in the order typed.
    pub words: Vec<String>,
}

fn straighten_apostrophes(text: &str) -> String {
    text.replace(['\u{2018}', '\u{2019}'], "'")
}

/// Keep accents: the server index folds Latin accents, and stripping marks breaks
/// Korean/Japanese. Every `long` token must match; `short` tokens only narrow hits. No long tokens
/// means no search. Two CJK characters count as long.
pub fn message_search_tokens(query: &str) -> MessageSearchTokens {
    // The index stores apostrophes straight, as `indexedMessageText` writes them.
    let prepared = nfc(&straighten_apostrophes(strip_wrapping_quotes(query))).to_lowercase();
    let words: Vec<String> = split_whitespace_runs(&prepared)
        .map(str::to_owned)
        .collect();
    let searchable = |token: &str| {
        let length = token.chars().count();
        length >= MESSAGE_TOKEN_MIN_LENGTH || (length == 2 && has_cjk_word(token))
    };
    MessageSearchTokens {
        long: words
            .iter()
            .filter(|token| searchable(token))
            .cloned()
            .collect(),
        short: words
            .iter()
            .filter(|token| !searchable(token))
            .cloned()
            .collect(),
        words,
    }
}

/// The query's words side by side as whole words, as typed, whatever whitespace is between them
/// and ignoring case: the TypeScript's
/// `/(?<![\p{L}\p{N}])word1\s+word2…(?![\p{L}\p{N}])/iu`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagePhrase {
    words: Vec<Vec<u32>>,
}

/// The single-code-point case folding `/iu` compares by (`Canonicalize`): a code point's simple
/// lowercase, except where Unicode's simple case folding differs from it.
fn simple_case_fold(code: u32) -> u32 {
    let folded = match code {
        0x00B5 => 0x03BC,
        0x017F => 0x0073,
        0x0345 | 0x1FBE => 0x03B9,
        0x03C2 => 0x03C3,
        0x03D0 => 0x03B2,
        0x03D1 => 0x03B8,
        0x03D5 => 0x03C6,
        0x03D6 => 0x03C0,
        0x03F0 => 0x03BA,
        0x03F1 => 0x03C1,
        0x03F5 => 0x03B5,
        0x1E9B => 0x1E61,
        _ => 0,
    };
    if folded != 0 {
        return folded;
    }
    let Some(character) = char::from_u32(code) else {
        return code;
    };
    let mut lower = character.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(single), None) => u32::from(single),
        _ => code,
    }
}

impl MessagePhrase {
    /// `phrase.exec(text)?.index`: where the words first sit together, in UTF-16 units.
    pub fn exec(&self, text: &str) -> Option<usize> {
        self.exec_units(&units(text))
    }

    fn exec_units(&self, text: &[u16]) -> Option<usize> {
        // Code points with their UTF-16 offsets; a lone surrogate stays one unit.
        let mut points: Vec<(usize, u32)> = Vec::with_capacity(text.len());
        let mut offset = 0;
        for decoded in char::decode_utf16(text.iter().copied()) {
            match decoded {
                Ok(character) => {
                    points.push((offset, u32::from(character)));
                    offset += character.len_utf16();
                }
                Err(error) => {
                    points.push((offset, u32::from(error.unpaired_surrogate())));
                    offset += 1;
                }
            }
        }
        let code = |index: usize| points.get(index).map(|(_, code)| *code);
        let is_space = |index: usize| {
            code(index)
                .and_then(char::from_u32)
                .is_some_and(is_js_space)
        };
        'start: for start in 0..=points.len() {
            if start > 0 && cp_is(code(start - 1), is_alphanumeric) {
                continue;
            }
            let mut position = start;
            for (index, word) in self.words.iter().enumerate() {
                if index > 0 {
                    let spaces_start = position;
                    while is_space(position) {
                        position += 1;
                    }
                    if position == spaces_start {
                        continue 'start;
                    }
                }
                for expected in word {
                    match code(position) {
                        Some(actual)
                            if actual == *expected
                                || simple_case_fold(actual) == simple_case_fold(*expected) =>
                        {
                            position += 1;
                        }
                        _ => continue 'start,
                    }
                }
            }
            if cp_is(code(position), is_alphanumeric) {
                continue;
            }
            return Some(points.get(start).map_or(offset, |(at, _)| *at));
        }
        None
    }
}

/// Matches the query's words side by side as whole words, as typed, whatever whitespace is
/// between them and ignoring case; `None` for a single word.
pub fn message_phrase(query: &str) -> Option<MessagePhrase> {
    let MessageSearchTokens { words, .. } = message_search_tokens(query);
    (words.len() > 1).then(|| MessagePhrase {
        words: words
            .iter()
            .map(|word| word.chars().map(u32::from).collect())
            .collect(),
    })
}

// Words written together, as typed, rank above the same words apart, as in titles; words near
// each other rank above words far apart.
const MESSAGE_PHRASE_BONUS: f64 = 0.25;
const MESSAGE_NEAR_BONUS: f64 = 0.1;
// About what a result row shows.
const MESSAGE_NEAR_SPAN: f64 = 60.0;

// A message token shorter than this must start a word: "fts" is not in "drafts".
const MESSAGE_WORD_START_LENGTH: usize = 4;
const MESSAGE_PREFIX: f64 = 0.8;

fn starts_word_at(text: &[u16], index: usize) -> bool {
    let character = unit_at(text, index);
    // A token that opens with punctuation (such as ".ts") brings its own boundary.
    if !cp_is(character, is_alphanumeric) && !cp_is(character, is_symbol) {
        return true;
    }
    let Some(character) = character else {
        return true;
    };
    is_word_start(
        unit_before(text, index, 2),
        unit_before(text, index, 1),
        character,
        unit_at(text, index + 1),
    )
}

// Whether a word ends right before `end` in `text`.
fn ends_word_at(text: &[u16], end: usize) -> bool {
    end >= text.len() || !unit_is(text, end, is_alphanumeric) || starts_word_at(text, end)
}

/// `/^(?=[a-f]*\d)[0-9a-f]{7,}$/i`: a commit SHA or UUID part, seven or more hex characters with
/// a digit.
fn is_hex_id(text: &[u16]) -> bool {
    text.len() >= 7
        && text
            .iter()
            .all(|unit| u8::try_from(*unit).is_ok_and(|byte| byte.is_ascii_hexdigit()))
        && text
            .iter()
            .any(|unit| u8::try_from(*unit).is_ok_and(|byte| byte.is_ascii_digit()))
}

struct FoundToken {
    at: Vec<usize>,
    quality: f64,
}

// Where `token` best sits in `folded`, a fold of `text`: every place it is a whole word, else a
// word start, else inside a word. Hits past the start of a hex ID do not count ("cafe" in
// "7cafe52bb8"), though a pasted SHA prefix does.
fn find_message_token(
    text: &[u16],
    folded: &[u16],
    token: &[u16],
    first_only: bool,
) -> Option<FoundToken> {
    let mut quality = 0.0;
    let mut at: Vec<usize> = Vec::new();
    // The letters-and-digits run around the hit, kept for later hits in the same run: rescanning
    // it per hit is quadratic in a long run ("0000" in a hex dump).
    let mut run_start = 0;
    let mut run_end: Option<usize> = None;
    let mut run_hex = false;
    let mut found = find_from(folded, token, 0);
    while let Some(index) = found {
        found = find_from(folded, token, index + 1);
        if run_end.is_none_or(|end| index + token.len() > end) {
            let mut start = index;
            while start > 0 && unit_is(text, start - 1, is_alphanumeric) {
                start -= 1;
            }
            let mut end = index + token.len();
            while end < text.len() && unit_is(text, end, is_alphanumeric) {
                end += 1;
            }
            run_start = start;
            run_end = Some(end);
            run_hex = is_hex_id(text.get(start..end).unwrap_or(&[]));
        }
        if run_hex && run_start < index {
            continue;
        }
        let quality_here = if !starts_word_at(text, index) {
            MID_WORD
        } else if ends_word_at(text, index + token.len()) {
            1.0
        } else {
            MESSAGE_PREFIX
        };
        if quality_here > quality {
            quality = quality_here;
            at = vec![index];
            if first_only && quality == 1.0 {
                return Some(FoundToken { at, quality });
            }
        } else if !first_only && quality_here == quality {
            at.push(index);
        }
    }
    (!at.is_empty()).then_some(FoundToken { at, quality })
}

/// How well a message matches a query; see `message_matcher`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MessageMatch {
    /// 1 when every searched word is a whole word, 0.8 when one only starts a word ("mode" in
    /// "model"), 0.3 when one only appears inside words, plus 0.25 when the words are written
    /// together as typed, else 0.1 when they sit within a row's width.
    pub quality: f64,
    /// Where a snippet should start to show the match, in UTF-16 units.
    pub offset: usize,
}

struct MessageToken {
    token: Vec<u16>,
    folded: Vec<u16>,
    non_ascii: bool,
    must_start_word: bool,
    grades: bool,
}

/// Grades messages against a query, so message hits rank like titles: `None` when a token is
/// missing or a short one never starts a word ("fts" in "drafts"). Case and accents are ignored,
/// as in the server's index. The query is prepared once, since the server grades thousands of
/// hits for it.
pub fn message_matcher(query: &str) -> impl Fn(&str) -> Option<MessageMatch> + use<> {
    let MessageSearchTokens { long, short, words } = message_search_tokens(query);
    let tokens: Vec<MessageToken> = long
        .iter()
        .chain(&short)
        .map(|token| MessageToken {
            token: units(token),
            // Marks go from the folded token: lowercasing "İ" adds one.
            folded: units(&remove_marks(&fold_in_place(token))),
            non_ascii: has_non_ascii(token),
            must_start_word: token.chars().count() < MESSAGE_WORD_START_LENGTH,
            // Too short to search, so it only narrows: grading by it would reorder results on
            // each keystroke while the next word is typed ("nvme s").
            grades: long.contains(token),
        })
        .collect();
    let phrase = message_phrase(query);
    // Accents typed or left out still read as written together: "cafe open" in "Café open".
    let folded_phrase = message_phrase(
        &words
            .iter()
            .map(|word| remove_marks(&fold_in_place(word)))
            .collect::<Vec<_>>()
            .join(" "),
    );
    let query_non_ascii = has_non_ascii(query);
    let long_count = long.len();
    move |text: &str| {
        let source = units(text);
        let lower = text.to_lowercase();
        // "İ" lowercases to two units, which would shift every offset after it.
        let plain = if utf16_len(&lower) == source.len() {
            units(&lower)
        } else {
            units(&fold_in_place(text))
        };
        let text_non_ascii = has_non_ascii(text);
        let mut folded: Option<Vec<u16>> = None;
        let mut quality: f64 = 1.0;
        let mut positions: Vec<Vec<usize>> = Vec::with_capacity(tokens.len());
        for token in &tokens {
            let mut found = find_message_token(&source, &plain, &token.token, tokens.len() == 1);
            // Accents typed or left out: "cafe" finds "Café", also after "cafeteria".
            if found.as_ref().is_none_or(|hit| hit.quality != 1.0)
                && !token.folded.is_empty()
                && (token.non_ascii || text_non_ascii)
            {
                let folded_text = folded.get_or_insert_with(|| units(&fold_in_place(text)));
                found = find_message_token(&source, folded_text, &token.folded, tokens.len() == 1);
            }
            let found = found?;
            if found.quality == MID_WORD && token.must_start_word {
                return None;
            }
            if token.grades {
                quality = quality.min(found.quality);
            }
            positions.push(found.at);
        }
        // Written together as typed: the snippet starts there. Apostrophes are straight in the
        // query, and straightening keeps offsets.
        let straight = |value: &[u16]| -> Vec<u16> {
            value
                .iter()
                .map(|unit| {
                    if matches!(unit, 0x2018 | 0x2019) {
                        0x27
                    } else {
                        *unit
                    }
                })
                .collect()
        };
        let mut together = phrase
            .as_ref()
            .and_then(|phrase| phrase.exec_units(&straight(&plain)));
        if together.is_none()
            && (query_non_ascii || text_non_ascii)
            && let Some(folded_phrase) = &folded_phrase
        {
            let folded_text = folded.get_or_insert_with(|| units(&fold_in_place(text)));
            together = folded_phrase.exec_units(&straight(folded_text));
        }
        if let Some(offset) = together {
            return Some(MessageMatch {
                quality: quality + MESSAGE_PHRASE_BONUS,
                offset,
            });
        }
        // Else the shortest stretch that holds every word: the snippet starts there, so it shows
        // them all, and words close together rank above words far apart ("lakebed perf").
        let (start, length) = shortest_span(&positions);
        Some(MessageMatch {
            quality: if long_count > 1 && length <= MESSAGE_NEAR_SPAN {
                quality + MESSAGE_NEAR_BONUS
            } else {
                quality
            },
            offset: start,
        })
    }
}

// The shortest stretch of text holding one place of each word, from each word's places in order:
// its start and length (infinite when there are no places).
fn shortest_span(places: &[Vec<usize>]) -> (usize, f64) {
    let mut hits: Vec<(usize, usize)> = places
        .iter()
        .enumerate()
        .flat_map(|(word, at)| at.iter().map(move |index| (*index, word)))
        .collect();
    hits.sort_by_key(|(index, _)| *index);
    let mut counts = vec![0usize; places.len()];
    let mut covered = 0;
    let mut best = (hits.first().map_or(0, |(index, _)| *index), f64::INFINITY);
    let mut left = 0;
    for &(index, word) in &hits {
        counts[word] += 1;
        if counts[word] == 1 {
            covered += 1;
        }
        while covered == places.len() {
            let (first_index, first_word) = hits[left];
            let length = (index - first_index) as f64;
            if length < best.1 {
                best = (first_index, length);
            }
            counts[first_word] -= 1;
            if counts[first_word] == 0 {
                covered -= 1;
            }
            left += 1;
        }
    }
    best
}

/// Ranges of `text` that contain a long message search token, for message snippets, ignoring
/// case and accents. Shorter tokens would light up half the snippet, and a short long token only
/// counts where it starts a word.
pub fn find_search_token_ranges(text: &str, query: &str) -> Vec<SearchRange> {
    // A `Map`: a repeated token keeps its first place and its last flag.
    let mut tokens: Vec<(Vec<u16>, bool)> = Vec::new();
    for token in message_search_tokens(query).long {
        let folded = units(&fold_search_query(&token));
        // Some tokens fold to nothing ("´´´"), which would match everywhere.
        if folded.is_empty() {
            continue;
        }
        let needs_word_start = token.chars().count() < MESSAGE_WORD_START_LENGTH;
        match tokens.iter_mut().find(|(existing, _)| *existing == folded) {
            Some(entry) => entry.1 = needs_word_start,
            None => tokens.push((folded, needs_word_start)),
        }
    }
    if tokens.is_empty() {
        return Vec::new();
    }
    let field = fold_search_field(text);
    let mut ranges: Vec<SearchRange> = Vec::new();
    for (token, needs_word_start) in &tokens {
        // A token that opens with punctuation brings its own boundary, as in scoring.
        let own_boundary = !unit_is(token, 0, is_alphanumeric) && !unit_is(token, 0, is_symbol);
        let mut found = find_from(&field.text, token, 0);
        while let Some(index) = found {
            if *needs_word_start && !own_boundary && !field.starts_at(index) {
                found = find_from(&field.text, token, index + 1);
                continue;
            }
            ranges.push(SearchRange {
                start: index,
                end: index + token.len(),
            });
            found = find_from(&field.text, token, index + token.len());
        }
    }
    merge_ranges(&ranges)
}

/// A plain or highlighted part of a text; see `split_search_text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchTextPart {
    pub text: String,
    pub highlighted: bool,
    /// UTF-16 offset of the part in the whole text.
    pub start: usize,
}

/// `text` cut into plain and highlighted parts at sorted, non-overlapping `ranges`.
pub fn split_search_text(text: &str, ranges: &[SearchRange]) -> Vec<SearchTextPart> {
    let source = units(text);
    let slice = |start: usize, end: usize| {
        let end = end.min(source.len());
        string_from_units(source.get(start.min(end)..end).unwrap_or(&[]))
    };
    let mut parts = Vec::new();
    let mut cursor = 0;
    for range in ranges {
        if range.start > cursor {
            parts.push(SearchTextPart {
                text: slice(cursor, range.start),
                highlighted: false,
                start: cursor,
            });
        }
        parts.push(SearchTextPart {
            text: slice(range.start, range.end),
            highlighted: true,
            start: range.start,
        });
        cursor = range.end;
    }
    if cursor < source.len() || parts.is_empty() {
        parts.push(SearchTextPart {
            text: slice(cursor, source.len()),
            highlighted: false,
            start: cursor,
        });
    }
    parts
}

// ---------------------------------------------------------------------------------------------
// Use: opens, picks and recency.

const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
/// Both activity recency and open counts halve every two weeks.
pub const SEARCH_RECENCY_HALF_LIFE_MS: f64 = 14.0 * DAY_MS;
/// Opens closer together than this count once, so flipping between threads is not frequency.
/// Clients skip sending them.
pub const THREAD_OPEN_DEDUPE_MS: f64 = 10.0 * 60.0 * 1000.0;
const THREAD_SEARCH_PICK_LIMIT: usize = 3;
/// Picked queries are stored this long; clients send no more.
const THREAD_SEARCH_PICK_MAX_LENGTH: usize = 32;
// Picks expire from the pick time; opening a thread another way must not extend their priority.
// They reorder word matches within a group, never the groups themselves.
const PICK_WINDOW_MS: f64 = 21.0 * DAY_MS;

/// `query` as a pick is stored and compared: folded, then cut to the stored length without
/// splitting an emoji in two. Clients and the server both use it, so a long pick matches its
/// query again.
pub fn picked_query(query: &str) -> String {
    let folded = units(&fold_search_query(query));
    let mut cut = &folded[..folded.len().min(THREAD_SEARCH_PICK_MAX_LENGTH)];
    if cut
        .last()
        .is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
    {
        cut = &cut[..cut.len() - 1];
    }
    js_trim(&string_from_units(cut)).to_owned()
}

fn decay(age_ms: f64) -> f64 {
    2f64.powf(-age_ms.max(0.0) / SEARCH_RECENCY_HALF_LIFE_MS)
}

/// A query a thread was picked for from search, and when (epoch ms).
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadOpenPick {
    pub query: String,
    pub at: f64,
}

/// Server-stored open history (`OrchestrationV2ThreadOpens`). Times are epoch milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadOpenStats {
    pub opened_at: f64,
    pub score: f64,
    pub picks: Vec<ThreadOpenPick>,
}

/// Next open stats after an open at `at`. `query` is the palette query that picked the thread,
/// when it was opened from search.
pub fn record_thread_open(
    previous: Option<&ThreadOpenStats>,
    at: f64,
    query: Option<&str>,
) -> ThreadOpenStats {
    let pick = picked_query(query.unwrap_or(""));
    // Picks that no longer count are not kept or synced.
    let earlier: Vec<ThreadOpenPick> = previous
        .map(|stats| stats.picks.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|entry| at - entry.at <= PICK_WINDOW_MS)
        .cloned()
        .collect();
    let picks = if pick.is_empty() {
        earlier
    } else {
        std::iter::once(ThreadOpenPick {
            query: pick.clone(),
            at,
        })
        .chain(earlier.into_iter().filter(|entry| entry.query != pick))
        .take(THREAD_SEARCH_PICK_LIMIT)
        .collect()
    };
    match previous {
        Some(stats) if at - stats.opened_at < THREAD_OPEN_DEDUPE_MS => ThreadOpenStats {
            opened_at: stats.opened_at,
            score: stats.score,
            picks,
        },
        Some(stats) => ThreadOpenStats {
            opened_at: at,
            score: stats.score * decay(at - stats.opened_at) + 1.0,
            picks,
        },
        None => ThreadOpenStats {
            opened_at: at,
            score: 1.0,
            picks,
        },
    }
}

/// A pull request of a thread, as search sees it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadSearchPullRequest {
    pub number: u64,
    pub title: Option<String>,
    /// Values such as URLs, matched only by the whole query.
    pub references: Vec<String>,
}

/// What thread search reads of a thread.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadSearchSubject {
    /// Matched only by the whole query, like references.
    pub id: Option<String>,
    pub title: String,
    pub branch: Option<String>,
    pub project_title: Option<String>,
    /// Only set with two or more environments; it tells same-named threads apart.
    pub environment_label: Option<String>,
    pub pull_requests: Vec<ThreadSearchPullRequest>,
    /// Latest user activity, in epoch ms.
    pub activity_at: Option<f64>,
    pub opens: Option<ThreadOpenStats>,
}

// Use reorders matches of about the same quality but never turns a mid-word hit on a busy thread
// into a better result than a whole word on a quiet one.
const USE_BOOST_LIMIT: f64 = 2.5;

/// How much use lifts a thread: 1 for a stale, never-opened thread, about 2 for one active
/// today, and up to 2.5 for threads opened often.
fn thread_usage_boost(thread: &ThreadSearchSubject, now: f64) -> f64 {
    let recency = thread
        .activity_at
        .map_or(0.0, |activity_at| decay(now - activity_at));
    let opens = thread
        .opens
        .as_ref()
        .map_or(0.0, |opens| opens.score * decay(now - opens.opened_at));
    USE_BOOST_LIMIT.min(1.0 + recency + 0.5 * (1.0 + opens).log2())
}

const REFERENCE_PREFIX_MIN: usize = 8;

// A number is never cut short: ".../pull/2288" is not pull request 22889.
fn not_cut(text: &[u16], end: usize) -> bool {
    !unit_is(text, end, is_number)
}

// IDs and URLs have many word starts, so field matching would let short queries hit every
// thread. Require a long prefix, or any long part containing a digit. Both are ASCII; lowercasing
// suffices.
fn match_reference(
    normalized_query: &str,
    thread: &ThreadSearchSubject,
) -> Option<SearchFieldsMatch> {
    let query = units(normalized_query);
    if query.len() < REFERENCE_PREFIX_MIN {
        return None;
    }
    let anywhere = normalized_query.chars().any(is_number);
    let matches = |reference: &str| {
        let folded = units(&reference.to_lowercase());
        let at = find_from(&folded, &query, 0);
        // A pasted link may go on past the reference: ".../pull/22889/files".
        if anywhere {
            at.is_some_and(|at| not_cut(&folded, at + query.len()))
                || (query.starts_with(&folded) && not_cut(&query, folded.len()))
        } else {
            at == Some(0)
        }
    };
    let id_matches = thread
        .id
        .as_deref()
        .is_some_and(|id| !id.is_empty() && matches(id));
    let reference_matches = thread.pull_requests.iter().any(|pull_request| {
        pull_request
            .references
            .iter()
            .any(|reference| matches(reference))
    });
    (id_matches || reference_matches).then(|| SearchFieldsMatch {
        quality: 0.6,
        whole_words: false,
        strong: true,
        primary_ranges: Vec::new(),
    })
}

/// The latest pick of the thread for this query, while it lasts.
fn active_pick<'a>(
    thread: &'a ThreadSearchSubject,
    normalized_query: &str,
    now: f64,
) -> Option<&'a ThreadOpenPick> {
    // Stored picks are cut to a length, so compare the query cut the same way.
    let query = picked_query(normalized_query);
    let prefix = utf16_len(&query) >= PICK_PREFIX_MIN_LENGTH;
    // The latest exact pick, else the latest pick the query starts.
    let mut exact: Option<&ThreadOpenPick> = None;
    let mut latest: Option<&ThreadOpenPick> = None;
    let picks = thread
        .opens
        .as_ref()
        .map(|opens| opens.picks.as_slice())
        .unwrap_or_default();
    for pick in picks {
        if now - pick.at > PICK_WINDOW_MS {
            continue;
        }
        if pick.query == query && exact.is_none_or(|current| pick.at > current.at) {
            exact = Some(pick);
        }
        let matches = pick.query == query || (prefix && pick.query.starts_with(&query));
        if matches && latest.is_none_or(|current| pick.at > current.at) {
            latest = Some(pick);
        }
    }
    exact.or(latest)
}

/// The field a hint names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMatchHintField {
    PullRequest,
    Branch,
    Project,
    Environment,
    Reference,
}

impl SearchMatchHintField {
    /// The wire spelling: `pull-request`, `branch`, `project`, `environment`, `reference`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PullRequest => "pull-request",
            Self::Branch => "branch",
            Self::Project => "project",
            Self::Environment => "environment",
            Self::Reference => "reference",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::PullRequest => "PR",
            Self::Branch => "Branch",
            Self::Project => "Project",
            Self::Environment => "Environment",
            Self::Reference => "ID or link",
        }
    }
}

/// `searchMatchHintLabel(field)` from `paletteSearchCopy.ts` with the default (`mFallback`)
/// resolver: the English label. Translated catalogs are not ported.
pub fn search_match_hint_label(field: SearchMatchHintField) -> &'static str {
    field.label()
}

/// Why a thread matched when its title shows no match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatchHint {
    pub field: SearchMatchHintField,
    pub label: String,
    pub text: String,
    pub ranges: Vec<SearchRange>,
}

const WORKTREE_PREFIXES: [&str; 3] = [WORKTREE_BRANCH_PREFIX, "t3", "t3code"];

/// `text.replace(WORKTREE_BRANCH_PREFIX_PATTERN, "")`, the pattern being
/// `^(?:(?:ortres|t3|t3code)/(?=\S)|(?:ortres|t3|t3code)-(?=[0-9a-f]{8}$))`.
///
/// Most threads' branches start with the app's own worktree prefix ("ortres/", and "t3/" or
/// "t3code/" from older versions), so "ortres connect" would match nearly every thread. Only
/// before more text, so typing "ortres/" does not empty the list for a keystroke.
fn strip_worktree_branch_prefix(text: &str) -> &str {
    for prefix in WORKTREE_PREFIXES {
        if let Some(rest) = text
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('/'))
            && rest.chars().next().is_some_and(|next| !is_js_space(next))
        {
            return rest;
        }
    }
    for prefix in WORKTREE_PREFIXES {
        if let Some(rest) = text
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('-'))
            && rest.len() == 8
            && rest
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return rest;
        }
    }
    text
}

/// `text.replace(/(^| )(?:ortres|t3|t3code)-(?=[0-9a-f]{1,8}(?: |$))/g, "$1")`: the flat prefix
/// anywhere in a query, while its hex is still being typed, so "ortres-abcd" and
/// "connect ortres-abcd1234" still reach the stripped branch field.
fn strip_flat_branch_query_prefixes(text: &str) -> String {
    let bytes = text.as_bytes();
    let flat_prefix_end = |start: usize| -> Option<usize> {
        WORKTREE_PREFIXES.iter().find_map(|prefix| {
            let after = start + prefix.len() + 1;
            let rest = bytes.get(after..)?;
            if !bytes[start..].starts_with(prefix.as_bytes()) || bytes[after - 1] != b'-' {
                return None;
            }
            let hex = rest
                .iter()
                .take_while(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
                .count();
            ((1..=8).contains(&hex) && rest.get(hex).is_none_or(|byte| *byte == b' '))
                .then_some(after)
        })
    };
    let mut output = String::with_capacity(text.len());
    let mut copied = 0;
    let mut index = 0;
    while index < bytes.len() {
        let matched = if index == 0 {
            flat_prefix_end(0).map(|end| ("", end))
        } else {
            None
        }
        .or_else(|| {
            (bytes[index] == b' ')
                .then(|| flat_prefix_end(index + 1))
                .flatten()
                .map(|end| (" ", end))
        });
        match matched {
            Some((kept, end)) => {
                output.push_str(&text[copied..index]);
                output.push_str(kept);
                copied = end;
                index = end;
            }
            None => index += 1,
        }
    }
    output.push_str(&text[copied..]);
    output
}

fn searchable_branch(branch: Option<&str>) -> Option<&str> {
    branch
        .filter(|branch| !branch.is_empty())
        .map(strip_worktree_branch_prefix)
}

fn non_empty(text: Option<&str>) -> Option<&str> {
    text.filter(|text| !text.is_empty())
}

/// The field that explains a match whose title shows none: the first that holds the whole query,
/// else, past the words the project or environment holds, the first that holds the rest
/// ("lakebed perf" in project "lakebed" with the PR title "perf: …").
fn match_hint(
    normalized_query: &str,
    thread: &ThreadSearchSubject,
    typos: bool,
) -> Option<SearchMatchHint> {
    let mut candidates: Vec<(SearchMatchHintField, Option<String>)> = thread
        .pull_requests
        .iter()
        .map(|pull_request| {
            let title = non_empty(pull_request.title.as_deref())
                .map(|title| format!(" {title}"))
                .unwrap_or_default();
            (
                SearchMatchHintField::PullRequest,
                Some(format!("#{}{title}", pull_request.number)),
            )
        })
        .collect();
    candidates.push((
        SearchMatchHintField::Branch,
        searchable_branch(thread.branch.as_deref()).map(str::to_owned),
    ));
    candidates.push((SearchMatchHintField::Project, thread.project_title.clone()));
    candidates.push((
        SearchMatchHintField::Environment,
        thread.environment_label.clone(),
    ));
    let holds = |text: &str, query: &str| {
        match_search_fields(query, &[WeightedSearchField::new(text, 1.0)], typos)
            .map(|found| found.primary_ranges)
    };
    let hint_for = |query: &str| {
        candidates.iter().find_map(|(field, text)| {
            let text = non_empty(text.as_deref())?;
            let ranges = holds(text, query)?;
            Some(SearchMatchHint {
                field: *field,
                label: field.label().to_owned(),
                text: text.to_owned(),
                ranges,
            })
        })
    };
    if let Some(whole) = hint_for(normalized_query) {
        return Some(whole);
    }
    let contexts: Vec<&str> = [
        thread.project_title.as_deref(),
        thread.environment_label.as_deref(),
    ]
    .into_iter()
    .filter_map(non_empty)
    .collect();
    let rest = normalized_query
        .split(' ')
        .filter(|token| !contexts.iter().any(|text| holds(text, token).is_some()))
        .collect::<Vec<_>>()
        .join(" ");
    if !rest.is_empty() && rest != normalized_query {
        hint_for(&rest)
    } else {
        None
    }
}

fn thread_search_fields(thread: &ThreadSearchSubject) -> (Vec<String>, Vec<WeightedFieldSpec>) {
    let mut values = vec![thread.title.clone()];
    let mut specs = vec![WeightedFieldSpec {
        weight: 1.0,
        context: false,
        mid_word: true,
    }];
    let mut push = |value: String, weight: f64, context: bool| {
        values.push(value);
        specs.push(WeightedFieldSpec {
            weight,
            context,
            mid_word: false,
        });
    };
    for pull_request in &thread.pull_requests {
        push(format!("#{}", pull_request.number), 1.0, false);
        if let Some(title) = non_empty(pull_request.title.as_deref()) {
            push(title.to_owned(), 0.5, false);
        }
    }
    if let Some(branch) = searchable_branch(thread.branch.as_deref())
        && !branch.is_empty()
    {
        push(branch.to_owned(), 0.6, false);
    }
    if let Some(project) = non_empty(thread.project_title.as_deref()) {
        push(project.to_owned(), 0.25, true);
    }
    if let Some(environment) = non_empty(thread.environment_label.as_deref()) {
        push(environment.to_owned(), 0.25, true);
    }
    (values, specs)
}

#[derive(Debug, Clone, Copy)]
struct WeightedFieldSpec {
    weight: f64,
    context: bool,
    mid_word: bool,
}

/// `/^(?:pr|pull request|pull)\s*(?=#?\d)/`
fn strip_pull_request_word(text: &str) -> &str {
    for word in ["pr", "pull request", "pull"] {
        if let Some(rest) = text.strip_prefix(word) {
            let rest = rest.trim_start_matches(is_js_space);
            let digits = rest.strip_prefix('#').unwrap_or(rest);
            if digits.as_bytes().first().is_some_and(u8::is_ascii_digit) {
                return rest;
            }
        }
    }
    text
}

// Strip pull request prefixes and the worktree prefix so queries match the stored fields.
fn thread_field_query(normalized_query: &str) -> String {
    let query = strip_pull_request_word(normalized_query);
    let query = query
        .strip_prefix('#')
        .map_or(query, |rest| rest.trim_start_matches(is_js_space));
    strip_flat_branch_query_prefixes(strip_worktree_branch_prefix(query))
}

/// Builds the hint for a thread match whose title shows no match; see
/// `ThreadSearchMatch::explain`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadMatchExplanation<'a> {
    thread: &'a ThreadSearchSubject,
    normalized_query: String,
    field_query: String,
    typos: bool,
    reference: bool,
    checked: Option<SearchMatchHint>,
}

impl ThreadMatchExplanation<'_> {
    /// Why the thread matched, for the result row.
    pub fn hint(&self) -> Option<SearchMatchHint> {
        if self.reference {
            return Some(SearchMatchHint {
                field: SearchMatchHintField::Reference,
                label: SearchMatchHintField::Reference.label().to_owned(),
                text: self.normalized_query.clone(),
                ranges: Vec::new(),
            });
        }
        self.checked
            .clone()
            .or_else(|| match_hint(&self.field_query, self.thread, self.typos))
    }
}

/// A thread's match for a query; see `score_thread_search`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadSearchMatch<'a> {
    /// Match quality times use; what results sort by.
    pub score: f64,
    /// Match quality alone; see `rank_search_groups`.
    pub quality: f64,
    pub whole_words: bool,
    /// Every token matched at a word start; see `rank_search_groups`.
    pub strong: bool,
    /// Matched ranges in the title.
    pub ranges: Vec<SearchRange>,
    /// Why the thread matched when its title shows no match, for the result row. Built on demand,
    /// so only the rows shown pay for it.
    pub explain: Option<ThreadMatchExplanation<'a>>,
    /// When the thread was picked for this query, while that pick lasts.
    pub picked_at: Option<f64>,
    /// Picked for exactly this query, before newer picks for longer ones.
    pub picked_exactly: bool,
    /// Below the whole-name class; see `score_thread_search`.
    pub group_quality: f64,
}

/// Options for `score_thread_search`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadSearchOptions {
    pub typos: bool,
    /// Palette picks; off where a pick would show up unexplained, such as a sidebar filter or an
    /// agent's search.
    pub picks: bool,
}

impl Default for ThreadSearchOptions {
    fn default() -> Self {
        Self {
            typos: false,
            picks: true,
        }
    }
}

/// Scores a thread for a normalized query, or `None` when it does not match. Titles and pull
/// request numbers count fully, pull request titles and branches less, project and environment
/// names least.
pub fn score_thread_search<'a>(
    normalized_query: &str,
    thread: &'a ThreadSearchSubject,
    now: f64,
    options: ThreadSearchOptions,
) -> Option<ThreadSearchMatch<'a>> {
    let (values, specs) = thread_search_fields(thread);
    let fields: Vec<WeightedSearchField<'_>> = values
        .iter()
        .zip(&specs)
        .map(|(value, spec)| WeightedSearchField {
            value,
            weight: spec.weight,
            context: spec.context,
            mid_word: spec.mid_word,
            ..WeightedSearchField::default()
        })
        .collect();
    let field_query = thread_field_query(normalized_query);
    let field_match = match_search_fields(&field_query, &fields, options.typos);
    let reference_match = if field_match.is_some() {
        None
    } else {
        match_reference(normalized_query, thread)
    };
    let is_reference = reference_match.is_some();
    let found = field_match.or(reference_match)?;
    // A row whose title shows no match must say why. With several words, one that cannot (its
    // words spread over unrelated fields) is a coincidence and is left out; a single word always
    // sits in the field that matched it, so its hint waits until the row is shown.
    let title_shows_match = !found.primary_ranges.is_empty();
    let check_hint = !title_shows_match && !is_reference && field_query.contains(' ');
    let checked = if check_hint {
        match_hint(&field_query, thread, options.typos)
    } else {
        None
    };
    if check_hint && checked.is_none() {
        return None;
    }
    let explain = (!title_shows_match).then(|| ThreadMatchExplanation {
        thread,
        normalized_query: normalized_query.to_owned(),
        field_query: field_query.clone(),
        typos: options.typos,
        reference: is_reference,
        checked,
    });
    let pick = if options.picks {
        active_pick(thread, normalized_query, now)
    } else {
        None
    };
    let picked_exactly = pick.is_some_and(|pick| pick.query == picked_query(normalized_query));
    Some(ThreadSearchMatch {
        score: found.quality * thread_usage_boost(thread, now),
        quality: found.quality,
        whole_words: found.whole_words,
        // A thread's whole title never lifts its group over a command or project of that name:
        // every new thread is titled "New thread" for a while.
        group_quality: found.quality.min(WHOLE_NAME - 0.01),
        strong: found.strong,
        ranges: found.primary_ranges,
        explain,
        picked_at: pick.map(|pick| pick.at),
        picked_exactly,
    })
}

/// When the user last used a thread: their last message or their last open.
pub fn thread_recent_use(thread: &ThreadSearchSubject) -> f64 {
    thread
        .activity_at
        .unwrap_or(0.0)
        .max(thread.opens.as_ref().map_or(0.0, |opens| opens.opened_at))
}

/// How strongly a thread's messages match among matches of one quality: a thread that keeps using
/// the word outweighs a recent passing mention, as hits count for more than recency or use (21
/// hits about 5.5, one hit 2).
fn message_match_weight(hits: f64) -> f64 {
    1.0 + (1.0 + hits).log2()
}

/// The fields of a message search hit that `rank_message_matches` reads.
pub trait MessageSearchHit {
    /// `MessageMatch::quality`; older servers send none, and their matches count as words.
    fn quality(&self) -> Option<f64> {
        None
    }
    /// How many of the thread's messages matched.
    fn hits(&self) -> Option<f64> {
        None
    }
    /// ISO time of the matched message.
    fn message_created_at(&self) -> Option<&str> {
        None
    }
}

/// Options for `rank_message_matches`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RankMessageOptions {
    pub picks: bool,
    /// Reserve message rows for threads the palette has not already listed.
    pub without_title_matches: bool,
}

impl Default for RankMessageOptions {
    fn default() -> Self {
        Self {
            picks: true,
            without_title_matches: false,
        }
    }
}

/// Sign of a JavaScript comparator's number: `NaN` and 0 tie.
fn sign(value: f64) -> Ordering {
    value.partial_cmp(&0.0).unwrap_or(Ordering::Equal)
}

/// Message hits ranked like the palette lists them; `subject_of` finds a hit's thread, and hits
/// without one are dropped.
pub fn rank_message_matches<'a, 's, T: MessageSearchHit>(
    matches: &'a [T],
    subject_of: impl Fn(&T) -> Option<&'s ThreadSearchSubject>,
    normalized_query: &str,
    now: f64,
    options: RankMessageOptions,
) -> Vec<&'a T> {
    struct Ranked<'a, T> {
        hit: &'a T,
        quality: f64,
        picked_at: f64,
        score: f64,
    }
    let mut ranked: Vec<Ranked<'a, T>> = matches
        .iter()
        .filter_map(|hit| {
            let subject = subject_of(hit)?;
            if options.without_title_matches
                && score_thread_search(
                    normalized_query,
                    subject,
                    now,
                    ThreadSearchOptions {
                        typos: false,
                        picks: false,
                    },
                )
                .is_some()
            {
                return None;
            }
            Some(Ranked {
                hit,
                quality: hit.quality().unwrap_or(1.0),
                picked_at: if options.picks {
                    active_pick(subject, normalized_query, now).map_or(0.0, |pick| pick.at)
                } else {
                    0.0
                },
                score: message_match_weight(hit.hits().unwrap_or(1.0))
                    * thread_usage_boost(subject, now),
            })
        })
        .collect();
    ranked.sort_by(|left, right| {
        // Word matches first; among them a pick, then the closer match.
        let word = |entry: &Ranked<'_, T>| f64::from(u8::from(entry.quality >= MESSAGE_PREFIX));
        sign(word(right) - word(left))
            .then_with(|| sign(right.picked_at - left.picked_at))
            .then_with(|| sign(right.quality - left.quality))
            .then_with(|| sign(right.score - left.score))
            .then_with(|| {
                locale_compare(
                    right.hit.message_created_at().unwrap_or(""),
                    left.hit.message_created_at().unwrap_or(""),
                )
            })
    });
    ranked.into_iter().map(|entry| entry.hit).collect()
}

/// Palette limits shared by web and mobile.
pub const PALETTE_THREAD_LIMIT: usize = 20;
pub const PALETTE_MESSAGE_LIMIT: usize = 10;
/// Next to matching threads, other groups show only their best few rows.
pub const PALETTE_SECONDARY_LIMIT: usize = 3;

// Whole words and prefixes share a class so "Compact" does not lift settings over "Compaction".
fn match_class(quality: f64) -> u8 {
    if quality >= WHOLE_NAME {
        3
    } else if quality >= 0.7 {
        2
    } else if quality >= 0.4 {
        1
    } else {
        0
    }
}

/// The fields of a match that `rank_search_groups` reads.
pub trait RankableMatch {
    fn score(&self) -> f64;
    fn quality(&self) -> f64;
    fn strong(&self) -> bool;
    fn picked_at(&self) -> Option<f64> {
        None
    }
    fn picked_exactly(&self) -> bool {
        false
    }
    fn group_quality(&self) -> Option<f64> {
        None
    }
    fn whole_words(&self) -> Option<bool> {
        None
    }
}

impl RankableMatch for ThreadSearchMatch<'_> {
    fn score(&self) -> f64 {
        self.score
    }
    fn quality(&self) -> f64 {
        self.quality
    }
    fn strong(&self) -> bool {
        self.strong
    }
    fn picked_at(&self) -> Option<f64> {
        self.picked_at
    }
    fn picked_exactly(&self) -> bool {
        self.picked_exactly
    }
    fn group_quality(&self) -> Option<f64> {
        Some(self.group_quality)
    }
    fn whole_words(&self) -> Option<bool> {
        Some(self.whole_words)
    }
}

impl RankableMatch for SearchTermsMatch {
    fn score(&self) -> f64 {
        self.score
    }
    fn quality(&self) -> f64 {
        self.quality
    }
    fn strong(&self) -> bool {
        self.strong
    }
    fn group_quality(&self) -> Option<f64> {
        self.group_quality
    }
}

/// An item and its match.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedSearchItem<T, M> {
    pub item: T,
    pub r#match: M,
}

/// A group of items to rank; see `rank_search_groups`.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchGroup<G, T> {
    pub group: G,
    pub items: Vec<T>,
}

/// A group with its matching items, best first.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedSearchGroup<'a, G, T, M> {
    pub group: &'a G,
    pub ranked: Vec<RankedSearchItem<&'a T, M>>,
}

fn rank_groups<'a, G, T, M: RankableMatch>(
    groups: &[(&'a G, &'a [T])],
    mut score: impl FnMut(&'a T, bool, &'a G) -> Option<M>,
) -> Vec<RankedSearchGroup<'a, G, T, M>> {
    let mut rank = |typos: bool| -> Vec<RankedSearchGroup<'a, G, T, M>> {
        groups
            .iter()
            .map(|(group, items)| RankedSearchGroup {
                group: *group,
                ranked: items
                    .iter()
                    .filter_map(|item| {
                        score(item, typos, group).map(|found| RankedSearchItem {
                            item,
                            r#match: found,
                        })
                    })
                    .collect(),
            })
            .collect()
    };
    let mut ranked = rank(false);
    if !ranked
        .iter()
        .any(|entry| entry.ranked.iter().any(|item| item.r#match.strong()))
    {
        ranked = rank(true);
    }
    // Use cannot lift a project-only match above a title match or cross match classes. Picks
    // reorder word matches, keeping typos and mid-word hits below them. A longer-query pick must
    // not pass a whole-name match for the current query.
    let word_match = |found: &M| f64::from(match_class(found.quality()).min(2));
    let exact_pick_at = |found: &M| {
        if found.picked_exactly() {
            found.picked_at().unwrap_or(0.0)
        } else {
            0.0
        }
    };
    // Use reorders whole words or prefixes among themselves, never a prefix above a whole word.
    let whole_word = |found: &M| {
        f64::from(u8::from(
            found.whole_words().unwrap_or(found.quality() >= WHOLE_WORD),
        ))
    };
    let mut ordered: Vec<(RankedSearchGroup<'a, G, T, M>, u8, usize)> = ranked
        .into_iter()
        .enumerate()
        .filter(|(_, entry)| !entry.ranked.is_empty())
        .map(|(order, mut entry)| {
            entry.ranked.sort_by(|left, right| {
                let (left, right) = (&left.r#match, &right.r#match);
                sign(word_match(right) - word_match(left))
                    .then_with(|| sign(exact_pick_at(right) - exact_pick_at(left)))
                    .then_with(|| match_class(right.quality()).cmp(&match_class(left.quality())))
                    .then_with(|| {
                        sign(right.picked_at().unwrap_or(0.0) - left.picked_at().unwrap_or(0.0))
                    })
                    .then_with(|| sign(whole_word(right) - whole_word(left)))
                    .then_with(|| sign(right.score() - left.score()))
            });
            let best = entry
                .ranked
                .iter()
                .map(|item| {
                    match_class(
                        item.r#match
                            .group_quality()
                            .unwrap_or(item.r#match.quality()),
                    )
                })
                .max()
                .unwrap_or(0);
            (entry, best, order)
        })
        .collect();
    ordered.sort_by(|left, right| right.1.cmp(&left.1).then(left.2.cmp(&right.2)));
    ordered.into_iter().map(|(entry, _, _)| entry).collect()
}

/// Rank groups by match class to keep typing stable and thread use from outweighing equal
/// commands. Typos are tried only without word-start matches: they add noise beside real matches
/// and cost per key. `score` gets the item, whether typos count, and the group.
pub fn rank_search_groups<'a, G, T, M: RankableMatch>(
    groups: &'a [SearchGroup<G, T>],
    score: impl FnMut(&'a T, bool, &'a G) -> Option<M>,
) -> Vec<RankedSearchGroup<'a, G, T, M>> {
    let groups: Vec<(&'a G, &'a [T])> = groups
        .iter()
        .map(|group| (&group.group, group.items.as_slice()))
        .collect();
    rank_groups(&groups, score)
}

/// `rank_search_groups` for a single list.
pub fn rank_search_items<'a, T, M: RankableMatch>(
    items: &'a [T],
    mut score: impl FnMut(&'a T, bool) -> Option<M>,
) -> Vec<RankedSearchItem<&'a T, M>> {
    rank_groups(&[(&(), items)], |item, typos, _| score(item, typos))
        .into_iter()
        .next()
        .map(|group| group.ranked)
        .unwrap_or_default()
}

/// A command or setting's match for a query; see `score_search_terms`.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchTermsMatch {
    pub score: f64,
    pub quality: f64,
    /// The quality its group ranks by, when lower.
    pub group_quality: Option<f64>,
    pub strong: bool,
    pub ranges: Vec<SearchRange>,
}

const KEYWORD_QUALITY: f64 = 0.65;
// Below this, keyword prefixes match too much: "co" or "pro" would list most settings. A short
// query still matches a keyword it equals ("pr").
const KEYWORD_QUERY_MIN_LENGTH: usize = 4;

/// Scores a name (the first term) and its hidden keywords (the rest). Keywords count less so
/// hidden terms cannot lift a group above a matching name. Short queries need whole keywords to
/// avoid listing most settings for common prefixes.
pub fn score_search_terms<S: AsRef<str>>(
    normalized_query: &str,
    terms: &[S],
    typos: bool,
) -> Option<SearchTermsMatch> {
    // Filler words ("the ci") do not make a short query long.
    let meaningful = normalized_query
        .split(' ')
        .filter(|token| !is_filler(token))
        .collect::<Vec<_>>()
        .join(" ");
    let short = utf16_len(if meaningful.is_empty() {
        normalized_query
    } else {
        &meaningful
    }) < KEYWORD_QUERY_MIN_LENGTH;
    let fields: Vec<WeightedSearchField<'_>> = terms
        .iter()
        .enumerate()
        .map(|(index, value)| {
            if index == 0 {
                WeightedSearchField::new(value.as_ref(), 1.0)
            } else {
                // An alias typed in full ("pr") is deliberate, above a mere name prefix.
                WeightedSearchField {
                    whole_words: short,
                    keyword: true,
                    ..WeightedSearchField::new(value.as_ref(), if short { 0.8 } else { 0.6 })
                }
            }
        })
        .collect();
    let found = match_search_fields(normalized_query, &fields, typos)?;
    Some(SearchTermsMatch {
        score: found.quality,
        quality: found.quality,
        // Below the word-start class: a match only in hidden keywords must not put its group
        // above a result whose name matches. Inside the group an exact alias still beats a name
        // prefix ("pr" lists "Open pull requests" first).
        group_quality: found
            .primary_ranges
            .is_empty()
            .then(|| found.quality.min(KEYWORD_QUALITY)),
        strong: found.strong,
        ranges: found.primary_ranges,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    //! Ported case by case from `packages/shared/src/paletteSearch.test.ts`.
    //!
    //! Two fixtures differ from `main`: the rebrand commits renamed the thread titles
    //! "T3 Connect Tunnel Lifecycle Review", "T3 Code vs Gemini Token Volume" and
    //! "T3 Code vs Gemini" to "Ortres …", which no longer hold the words "t3 connect", "t3code" and
    //! "t3co" the cases type, so those two TypeScript cases fail on every platform. They use the
    //! original titles here; with them the TypeScript passes all 34 cases under Node 24.
    use std::collections::HashMap;

    use super::*;
    use pretty_assertions::assert_eq;

    const NOW: f64 = 1_792_713_600_000.0; // Date.UTC(2026, 9, 23)
    const DAY: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

    fn thread(title: &str) -> ThreadSearchSubject {
        ThreadSearchSubject {
            title: title.to_owned(),
            activity_at: Some(NOW - 30.0 * DAY),
            ..ThreadSearchSubject::default()
        }
    }

    fn opens(opened_at: f64, score: f64, picks: &[(&str, f64)]) -> Option<ThreadOpenStats> {
        Some(ThreadOpenStats {
            opened_at,
            score,
            picks: picks.iter().map(|(query, at)| pick(query, *at)).collect(),
        })
    }

    fn pick(query: &str, at: f64) -> ThreadOpenPick {
        ThreadOpenPick {
            query: query.to_owned(),
            at,
        }
    }

    fn pull_request(number: u64, title: Option<&str>) -> ThreadSearchPullRequest {
        ThreadSearchPullRequest {
            number,
            title: title.map(str::to_owned),
            references: Vec::new(),
        }
    }

    fn range(start: usize, end: usize) -> SearchRange {
        SearchRange { start, end }
    }

    fn with<F: FnOnce(&mut ThreadSearchSubject)>(title: &str, change: F) -> ThreadSearchSubject {
        let mut subject = thread(title);
        change(&mut subject);
        subject
    }

    fn score<'a>(query: &str, subject: &'a ThreadSearchSubject) -> Option<ThreadSearchMatch<'a>> {
        score_thread_search(query, subject, NOW, ThreadSearchOptions::default())
    }

    fn explain(query: &str, subject: &ThreadSearchSubject) -> Option<SearchMatchHint> {
        score(query, subject).and_then(|found| found.explain.and_then(|explain| explain.hint()))
    }

    fn rank_titles(query: &str, threads: &[ThreadSearchSubject]) -> Vec<String> {
        let normalized = fold_search_query(query);
        rank_search_items(threads, |subject, typos| {
            score_thread_search(
                &normalized,
                subject,
                NOW,
                ThreadSearchOptions { typos, picks: true },
            )
        })
        .into_iter()
        .map(|ranked| ranked.item.title.clone())
        .collect()
    }

    fn titles(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn score_message_match(text: &str, query: &str) -> Option<MessageMatch> {
        message_matcher(query)(text)
    }

    fn message(quality: f64, offset: usize) -> Option<MessageMatch> {
        Some(MessageMatch { quality, offset })
    }

    fn quality_of(text: &str, query: &str) -> Option<f64> {
        score_message_match(text, query).map(|found| found.quality)
    }

    fn offset_of(text: &str, query: &str) -> Option<usize> {
        score_message_match(text, query).map(|found| found.offset)
    }

    fn utf16_index_of(text: &str, needle: &str) -> usize {
        utf16_len(&text[..text.find(needle).unwrap()])
    }

    fn utf16_slice(text: &str, from: usize) -> String {
        string_from_units(&units(text)[from..])
    }

    fn busy(title: &str, open_score: f64) -> ThreadSearchSubject {
        with(title, |subject| {
            subject.activity_at = Some(NOW);
            subject.opens = opens(NOW, open_score, &[]);
        })
    }

    fn active_at(title: &str, at: f64) -> ThreadSearchSubject {
        with(title, |subject| subject.activity_at = Some(at))
    }

    fn opened(title: &str, stats: Option<ThreadOpenStats>) -> ThreadSearchSubject {
        with(title, |subject| subject.opens = stats)
    }

    // scoreThreadSearch

    #[test]
    fn palette_search_ranks_whole_words_over_prefixes_over_newer_mid_word_matches() {
        assert_eq!(
            rank_titles(
                "auth",
                &[
                    active_at("Fix oauth redirect", NOW),
                    thread("Authentication cleanup"),
                    thread("Share auth across worktrees"),
                ]
            ),
            titles(&[
                "Share auth across worktrees",
                "Authentication cleanup",
                "Fix oauth redirect"
            ])
        );
        assert_eq!(
            rank_titles(
                "share auth",
                &[
                    busy("Share authentication cleanup", 12.0),
                    active_at("Auth across worktrees to share", NOW - 90.0 * DAY),
                ]
            ),
            titles(&[
                "Auth across worktrees to share",
                "Share authentication cleanup"
            ])
        );
        assert_eq!(
            rank_titles(
                "ui",
                &[
                    active_at("Parse ui tokens", NOW - 200.0 * DAY),
                    busy("Polish UIs", 12.0),
                ]
            ),
            titles(&["Polish UIs", "Parse ui tokens"])
        );
        assert_eq!(
            rank_titles(
                "fix in sidebar",
                &[
                    active_at("Fix sidebar", NOW - 200.0 * DAY),
                    busy("Fix crash in sidebar", 12.0),
                    busy("Fix sidebar input focus", 6.0),
                ]
            ),
            titles(&[
                "Fix crash in sidebar",
                "Fix sidebar input focus",
                "Fix sidebar"
            ])
        );
        assert_eq!(
            rank_titles(
                "and",
                &[
                    active_at("Fix auth and sync", NOW - 200.0 * DAY),
                    busy("Android build", 12.0),
                ]
            ),
            titles(&["Android build", "Fix auth and sync"])
        );
    }

    #[test]
    fn palette_search_treats_camel_case_kebab_path_and_digit_boundaries_as_word_starts() {
        let starts = |title: &str, query: &str| {
            let subject = thread(title);
            score(query, &subject).map(|found| found.ranges)
        };
        assert_eq!(
            starts("useThreadSearch hook", "search"),
            Some(vec![range(9, 15)])
        );
        assert_eq!(
            starts("fix/sidebar-perf", "perf"),
            Some(vec![range(12, 16)])
        );
        assert_eq!(starts("Upgrade to pnpm12", "12"), Some(vec![range(15, 17)]));
        assert_eq!(
            starts("Fix JSONSchema parsing", "sch"),
            Some(vec![range(8, 11)])
        );
        assert_eq!(
            starts("Fix HTTPServer crash", "ser"),
            Some(vec![range(8, 11)])
        );
        assert_eq!(starts("Rename index.ts", ".ts"), Some(vec![range(12, 15)]));
        // A match is whole only where a word ends: "githuba" does not fill "GitHubActions".
        let actions = thread("GitHubActions setup");
        assert!(score("githuba", &actions).unwrap().quality < 1.0);
        assert_eq!(
            rank_titles(
                ".ts",
                &[thread("Fix parser.tsx"), thread("Rename index.ts")]
            ),
            titles(&["Rename index.ts", "Fix parser.tsx"])
        );
        // Short tokens never match mid-word.
        assert_eq!(score("ci", &thread("Decision log")), None);
    }

    #[test]
    fn palette_search_lets_recent_activity_and_frequent_opens_decide_between_equal_matches() {
        assert_eq!(
            rank_titles(
                "goldbug",
                &[
                    active_at("Goldbug epilogue", NOW - 20.0 * DAY),
                    active_at("Goldbug processes", NOW - DAY),
                ]
            ),
            titles(&["Goldbug processes", "Goldbug epilogue"])
        );
        assert_eq!(
            rank_titles(
                "goldbug",
                &[
                    active_at("Goldbug processes", NOW - DAY),
                    with("Goldbug notes", |subject| {
                        subject.activity_at = Some(NOW - 40.0 * DAY);
                        subject.opens = opens(NOW - DAY, 12.0, &[]);
                    }),
                ]
            ),
            titles(&["Goldbug notes", "Goldbug processes"])
        );
    }

    #[test]
    fn palette_search_puts_the_thread_picked_for_a_query_first_when_that_query_is_typed_again() {
        let threads = [
            opened(
                "Release checklist",
                opens(NOW - 5.0 * DAY, 1.0, &[("rel", NOW - 5.0 * DAY)]),
            ),
            active_at("Relay pairing", NOW),
        ];
        assert_eq!(
            rank_titles("rel", &threads),
            titles(&["Release checklist", "Relay pairing"])
        );
        // A pick never lifts a match inside a word above a word match.
        assert_eq!(
            rank_titles(
                "auth",
                &[
                    opened(
                        "Fix oauth redirect",
                        opens(NOW - DAY, 1.0, &[("auth", NOW - DAY)])
                    ),
                    thread("Share auth across worktrees"),
                ]
            ),
            titles(&["Share auth across worktrees", "Fix oauth redirect"])
        );
        // Two letters are too little to go on.
        assert_eq!(
            rank_titles("re", &threads),
            titles(&["Relay pairing", "Release checklist"])
        );
        // Once the query leaves the pick behind, the better match wins again.
        assert_eq!(rank_titles("rela", &threads), titles(&["Relay pairing"]));
        // An old pick fades with the thread's last open.
        let stale = [
            opened(
                "Release checklist",
                opens(NOW - 90.0 * DAY, 1.0, &[("rel", NOW - 90.0 * DAY)]),
            ),
            active_at("Relay pairing", NOW),
        ];
        assert_eq!(
            rank_titles("rel", &stale),
            titles(&["Relay pairing", "Release checklist"])
        );
        // Opening an old pick some other way does not revive it over a newer pick.
        let reopened = [
            opened(
                "Release checklist",
                opens(NOW - DAY, 2.0, &[("rel", NOW - 30.0 * DAY)]),
            ),
            opened(
                "Relay pairing",
                opens(NOW - DAY, 1.0, &[("rel", NOW - DAY)]),
            ),
        ];
        assert_eq!(
            rank_titles("rel", &reopened),
            titles(&["Relay pairing", "Release checklist"])
        );
        // The latest pick for a query wins over an earlier one with a better title match.
        let repicked = [
            opened("Deploy", opens(NOW - DAY, 1.0, &[("deploy", NOW - DAY)])),
            opened(
                "Deploy timeout on Railway",
                opens(NOW, 1.0, &[("deploy", NOW)]),
            ),
        ];
        assert_eq!(
            rank_titles("deploy", &repicked),
            titles(&["Deploy timeout on Railway", "Deploy"])
        );
        // A thread's exact pick counts even after a newer pick for a longer query.
        let exact = [
            opened(
                "Fix browser",
                opens(NOW, 2.0, &[("fix browser", NOW), ("fix", NOW - 2.0 * DAY)]),
            ),
            opened("Fix sidebar", opens(NOW - DAY, 1.0, &[("fix", NOW - DAY)])),
        ];
        assert_eq!(
            rank_titles("fix", &exact),
            titles(&["Fix sidebar", "Fix browser"])
        );
        // A pick for a longer query does not pass the thread named by the query.
        let named = [
            opened(
                "Lakebed perf audit",
                opens(NOW, 1.0, &[("lakebed perf", NOW)]),
            ),
            thread("Lakebed"),
        ];
        assert_eq!(
            rank_titles("lakebed", &named),
            titles(&["Lakebed", "Lakebed perf audit"])
        );
    }

    #[test]
    fn palette_search_finds_a_branch_pasted_with_the_apps_worktree_prefix() {
        let subject = with("Cmd+K search", |subject| {
            subject.branch = Some("t3/cmdk-search-v2".to_owned());
        });
        assert!(score(&fold_search_query("t3/cmdk-search-v2"), &subject).is_some());
        assert!(score(&fold_search_query("t3/cmdk"), &subject).is_some());
        let current = with("Cmd+K search", |subject| {
            subject.branch = Some("ortres/cmdk-search-v2".to_owned());
        });
        assert!(score(&fold_search_query("ortres/cmdk-search-v2"), &current).is_some());
        assert!(score(&fold_search_query("ortres/cmdk"), &current).is_some());
    }

    #[test]
    fn palette_search_ranks_a_title_holding_the_words_above_the_apps_branch_prefix_and_project() {
        let mut diagnose = busy("Diagnose Connect provisioning failures", 6.0);
        diagnose.branch = Some("t3/diagnose-connect".to_owned());
        diagnose.project_title = Some("t3code".to_owned());
        let review = with("T3 Connect Tunnel Lifecycle Review", |subject| {
            subject.project_title = Some("t3code".to_owned());
        });
        assert_eq!(
            rank_titles("t3 connect", &[diagnose, review]).first(),
            Some(&"T3 Connect Tunnel Lifecycle Review".to_owned())
        );
        let mut sidebar = busy("Fix sidebar lag", 6.0);
        sidebar.project_title = Some("t3code".to_owned());
        sidebar.branch = Some("t3code/sidebar".to_owned());
        let volume = with("T3 Code vs Gemini Token Volume", |subject| {
            subject.project_title = Some("slophouse".to_owned());
        });
        assert_eq!(
            rank_titles("t3code", &[sidebar, volume]).first(),
            Some(&"T3 Code vs Gemini Token Volume".to_owned())
        );
    }

    #[test]
    fn palette_search_matches_pull_request_numbers_branches_and_projects_with_every_token() {
        let subject = with("Trim model lists", |subject| {
            subject.branch = Some("t3/trim-mcp-models".to_owned());
            subject.project_title = Some("t3code".to_owned());
            subject.pull_requests = vec![pull_request(22889, Some("Smaller MCP payloads"))];
        });
        for query in [
            "#22889",
            "22889",
            "trim mcp",
            "payloads t3code",
            "models trim",
        ] {
            assert!(
                score(&fold_search_query(query), &subject).is_some(),
                "{query}"
            );
        }
        assert_eq!(score("trim lakebed", &subject), None);
    }

    #[test]
    fn palette_search_forgives_one_typo_only_when_nothing_matches_exactly() {
        let threads = [
            thread("Hosting alternatives to Railway"),
            thread("Trim MCP model lists"),
        ];
        assert_eq!(
            rank_titles("railwya", &threads),
            titles(&["Hosting alternatives to Railway"])
        );
        assert_eq!(
            rank_titles("trim mpc", &threads),
            titles(&["Trim MCP model lists"])
        );
        assert_eq!(
            rank_titles(
                "drga",
                &[
                    thread("Restore drag handles"),
                    thread("Organize indicators")
                ]
            ),
            titles(&["Restore drag handles"])
        );
        let stats = with("Stats", |subject| {
            subject.pull_requests = vec![pull_request(22189, None)];
        });
        assert_eq!(rank_titles("22889", &[stats]), titles(&[]));
        // Words with digits still forgive one.
        assert_eq!(
            rank_titles("t3coed", &[thread("t3code perf audit"), thread("Other")]),
            titles(&["t3code perf audit"])
        );
        assert_eq!(
            rank_titles("oath2", &[thread("Fix oauth2 redirect")]),
            titles(&["Fix oauth2 redirect"])
        );
        // A typo beats a mid-word accident: "ilde" is "idle", not the middle of "Builder".
        assert_eq!(
            rank_titles(
                "ilde",
                &[
                    thread("Typesafe App Builder"),
                    thread("De-risk idle tunnel cleanup")
                ]
            ),
            titles(&["De-risk idle tunnel cleanup", "Typesafe App Builder"])
        );
        // "ing" is not "Nightly": a three-letter typo keeps the first letter.
        assert_eq!(
            rank_titles("ing", &[thread("Nightly build fix")]),
            titles(&[])
        );
        // A short word may miss one letter while it is typed, but not change one.
        assert_eq!(
            rank_titles("srv", &[thread("Server restart"), thread("Other")]),
            titles(&["Server restart"])
        );
        assert_eq!(
            rank_titles("sidb", &[thread("Fix sidebar lag")]),
            titles(&["Fix sidebar lag"])
        );
        assert_eq!(
            rank_titles("cron", &[thread("Config cleanup")]),
            titles(&[])
        );
        // Filler words in a phrase-style query are not required, but alone they are.
        assert_eq!(
            rank_titles("fix the sidebar", &[thread("Fix Sidebar Lag")]),
            titles(&["Fix Sidebar Lag"])
        );
        assert_eq!(
            rank_titles("the", &[thread("Fix sidebar lag")]),
            titles(&[])
        );
        // A typed straight apostrophe finds a curly one.
        assert_eq!(
            rank_titles("don't", &[thread("Don\u{2019}t merge yet")]),
            titles(&["Don\u{2019}t merge yet"])
        );
        // Typos count across camelCase joins.
        assert_eq!(
            rank_titles("githbu", &[thread("GitHub API usage"), thread("Other")]),
            titles(&["GitHub API usage"])
        );
        assert_eq!(
            rank_titles("macso", &[thread("Fix macOS window"), thread("Other")]),
            titles(&["Fix macOS window"])
        );
        // "enter" is not "external" when the right thread is already there.
        assert_eq!(
            rank_titles(
                "cmd enter",
                &[thread("Fix Cmd+Enter"), thread("Open links external")]
            ),
            titles(&["Fix Cmd+Enter"])
        );
    }

    // queries that fold to empty words

    #[test]
    fn palette_search_returns_for_a_hash_and_a_space_or_marks_that_fold_to_nothing() {
        assert_eq!(
            rank_titles("# fix", &[thread("Fix sidebar lag")]),
            titles(&["Fix sidebar lag"])
        );
        assert_eq!(rank_titles("#", &[thread("Fix sidebar lag")]), titles(&[]));
        assert_eq!(
            rank_titles("\u{b4}\u{b4}\u{b4}", &[thread("Fix sidebar lag")]),
            titles(&[])
        );
        assert_eq!(score_search_terms("# fix", &["Fix sidebar"], false), None);
        assert_eq!(
            find_search_token_ranges("Fix sidebar", "\u{b4}\u{b4}\u{b4}"),
            Vec::new()
        );
        assert_eq!(
            score_message_match("Fix sidebar", "\u{b4}\u{b4}\u{b4}"),
            None
        );
    }

    // scoreThreadSearch beyond Latin text and titles

    #[test]
    fn palette_search_leaves_out_a_row_whose_words_only_meet_across_unrelated_fields() {
        let scattered = with("eMudhra certificate update request", |subject| {
            subject.pull_requests = vec![
                pull_request(22645, Some("fix model picker")),
                pull_request(22649, Some("CI speedups")),
            ];
        });
        assert_eq!(score("fix ci", &scattered), None);
        // The project explains its own words; one field explains the rest.
        let lakebed = with("Weekly notes", |subject| {
            subject.project_title = Some("lakebed".to_owned());
            subject.pull_requests = vec![pull_request(243, Some("perf: faster cold starts"))];
        });
        assert_eq!(
            explain("lakebed perf", &lakebed),
            Some(SearchMatchHint {
                field: SearchMatchHintField::PullRequest,
                label: "PR".to_owned(),
                text: "#243 perf: faster cold starts".to_owned(),
                ranges: vec![range(5, 9)],
            })
        );
    }

    #[test]
    fn palette_search_says_which_field_matched_when_the_title_does_not() {
        let subject = with("Trim model lists", |subject| {
            subject.branch = Some("t3/cleanup-payloads".to_owned());
            subject.pull_requests = vec![pull_request(22889, Some("Smaller MCP payloads"))];
        });
        for query in ["#22889", "pr 22889", "pr22889", "pull request #22889"] {
            assert_eq!(
                explain(&fold_search_query(query), &subject),
                Some(SearchMatchHint {
                    field: SearchMatchHintField::PullRequest,
                    label: "PR".to_owned(),
                    text: "#22889 Smaller MCP payloads".to_owned(),
                    ranges: vec![range(1, 6)],
                }),
                "{query}"
            );
        }
        // The app's own worktree prefix is not part of what the branch says.
        assert_eq!(
            explain("cleanup", &subject),
            Some(SearchMatchHint {
                field: SearchMatchHintField::Branch,
                label: "Branch".to_owned(),
                text: "cleanup-payloads".to_owned(),
                ranges: vec![range(0, 7)],
            })
        );
        assert_eq!(explain("trim", &subject), None);
        assert!(score("trim", &subject).unwrap().explain.is_none());
        // Nor is it in the flat t3-<hex> form used when a `t3` branch blocks nested refs.
        let flat = with("Add search", |subject| {
            subject.branch = Some("t3-abcd1234".to_owned());
        });
        assert_eq!(score("t3", &flat), None);
        assert_eq!(score("t3 connect", &flat), None);
        assert!(score("abcd1234", &flat).is_some());
        let mut with_project = flat.clone();
        with_project.project_title = Some("connect".to_owned());
        for query in ["t3-abcd", "t3-abcd1234 connect", "connect t3-abcd1234"] {
            assert!(score(query, &with_project).is_some(), "{query}");
        }
    }

    #[test]
    fn palette_search_reads_letters_and_numbers_typed_together_without_typos_in_numbers() {
        let threads = [
            thread("Upgrade to pnpm 12"),
            thread("GPT-5 eval"),
            thread("iOS 26 support"),
            thread("Other"),
        ];
        assert_eq!(
            rank_titles("pnpm12", &threads),
            titles(&["Upgrade to pnpm 12"])
        );
        assert_eq!(rank_titles("gpt5", &threads), titles(&["GPT-5 eval"]));
        assert_eq!(rank_titles("ios26", &threads), titles(&["iOS 26 support"]));
        assert_eq!(rank_titles("pnpm13", &threads), titles(&[]));
    }

    #[test]
    fn palette_search_reads_whole_words_typed_together_but_not_scattered_letters() {
        let threads = [
            thread("VS Code extension settings"),
            thread("Fix UI bug in sidebar"),
            thread("I plan to open source all of lakebed in the next few weeks"),
        ];
        assert_eq!(
            rank_titles("vscode", &threads),
            titles(&["VS Code extension settings"])
        );
        assert_eq!(
            rank_titles("fixuibug", &threads),
            titles(&["Fix UI bug in sidebar"])
        );
        assert_eq!(rank_titles("lint", &threads), titles(&[]));
        // Short words before a mere prefix are a coincidence.
        assert_eq!(
            rank_titles("inth", &[thread("Show skill names in thread overview")]),
            titles(&[])
        );
        assert_eq!(
            rank_titles("tos", &[thread("Move Client State to Server")]),
            titles(&[])
        );
        assert_eq!(
            rank_titles("t3co", &[thread("T3 Code vs Gemini")]),
            titles(&["T3 Code vs Gemini"])
        );
        assert_eq!(
            rank_titles("\"sidebar lag\"", &[thread("Fix sidebar lag")]),
            titles(&["Fix sidebar lag"])
        );
        // A pasted query with a separate accent mark matches the composed title.
        assert_eq!(
            rank_titles("cafe\u{301}", &[thread("Caf\u{e9} menu")]),
            titles(&["Caf\u{e9} menu"])
        );
        // Three letters of the last word are enough, as it is typed.
        assert_eq!(
            rank_titles("gomod", &[thread("Migrate to Go modules")]),
            titles(&["Migrate to Go modules"])
        );
        // Joined words beat an earlier match inside a word.
        let joined = thread("Fixvscode and VS Code");
        assert_eq!(
            score("vscode", &joined).map(|found| found.quality),
            Some(0.6)
        );
        // A strong match elsewhere does not hide joined words.
        let old = with("Old work", |subject| {
            subject.branch = Some("vscode".to_owned());
            subject.activity_at = Some(NOW - 400.0 * DAY);
        });
        assert!(
            rank_titles("vscode", &[thread("VS Code remote support"), old])
                .contains(&"VS Code remote support".to_owned())
        );
    }

    #[test]
    fn palette_search_stores_picked_queries_without_splitting_an_emoji() {
        assert_eq!(
            picked_query(&format!("{}\u{1F680}", "a".repeat(31))),
            "a".repeat(31)
        );
        assert_eq!(picked_query("  Upl "), "upl");
        // Folded before it is cut, as stored and as compared.
        let spaced = "investigate    workspace thread reset bug";
        assert_eq!(
            picked_query(spaced),
            picked_query(&fold_search_query(spaced))
        );
    }

    #[test]
    fn palette_search_matches_emoji_in_titles() {
        assert_eq!(
            rank_titles(
                "\u{1F680}",
                &[thread("\u{1F680} Launch checklist"), thread("Launch notes")]
            ),
            titles(&["\u{1F680} Launch checklist"])
        );
    }

    #[test]
    fn palette_search_treats_each_chinese_or_japanese_character_as_a_word_start() {
        assert!(score("搜索", &thread("实现全文搜索")).is_some());
        assert!(score("検索", &thread("新しい検索機能")).is_some());
    }

    // scoreThreadSearch with heavy use and loose input

    #[test]
    fn palette_search_keeps_a_quiet_whole_word_above_a_mid_word_hit_on_a_thread_opened_daily() {
        let mut daily = record_thread_open(None, NOW - 60.0 * DAY, None);
        for day in (1..=59).rev() {
            daily = record_thread_open(Some(&daily), NOW - f64::from(day) * DAY, None);
        }
        let oauth = with("Fix oauth redirect", |subject| {
            subject.activity_at = Some(NOW);
            subject.opens = Some(daily);
        });
        assert_eq!(
            rank_titles(
                "auth",
                &[
                    oauth,
                    active_at("Share auth across worktrees", NOW - 90.0 * DAY)
                ]
            ),
            titles(&["Share auth across worktrees", "Fix oauth redirect"])
        );
    }

    #[test]
    fn palette_search_reads_a_word_and_the_start_of_the_next_typed_together() {
        let threads = [thread("Fix sidebar lag"), thread("Unrelated work")];
        assert_eq!(
            rank_titles("fixsid", &threads),
            titles(&["Fix sidebar lag"])
        );
        // A later "F" can start the run.
        assert_eq!(
            rank_titles("fixsid", &[thread("Feature: Fix sidebar lag")]),
            titles(&["Feature: Fix sidebar lag"])
        );
        assert_eq!(
            score("fixsid", &threads[0]).map(|found| found.ranges),
            Some(vec![range(0, 3), range(4, 7)])
        );
        // Initials are not words typed together.
        assert_eq!(rank_titles("fsl", &threads), titles(&[]));
    }

    #[test]
    fn palette_search_finds_nothing_rather_than_an_unrelated_thread_when_no_word_matches() {
        let threads = [
            thread("Projectless threads without Git"),
            thread("Concern about connection setup"),
            thread("Simplify worktree thread creation"),
            thread("Start a new conversation"),
            thread("Setting up the sentinel"),
            thread("I plan to open source all of lakebed in the next few weeks"),
            thread("Design notes"),
            thread("Link pull request to thread"),
        ];
        for query in ["posthog", "cron", "stripe", "gpu", "fxsb", "lint", "deno"] {
            assert_eq!(rank_titles(query, &threads), titles(&[]), "{query}");
        }
    }

    #[test]
    fn palette_search_matches_pieces_of_references_that_hold_a_number_and_environment_names() {
        let subject = with("Trim model lists", |subject| {
            subject.id = Some("thread-5fe6f59c-4976".to_owned());
            subject.environment_label = Some("BeeBox".to_owned());
            subject.pull_requests = vec![ThreadSearchPullRequest {
                number: 22889,
                title: None,
                references: vec![
                    "pingdotgg/t3code#22889".to_owned(),
                    "https://github.com/pingdotgg/t3code/pull/22889".to_owned(),
                ],
            }];
        });
        for query in [
            "t3code#22889",
            "github.com/pingdotgg/t3code/pull/22889",
            "https://github.com/pingdotgg/t3code/pull/22889/files",
            "5fe6f59c",
            "beebox",
        ] {
            assert!(
                score(&fold_search_query(query), &subject).is_some(),
                "{query}"
            );
        }
        assert_eq!(score("github.com", &subject), None);
        // A number is never cut short.
        for query in ["github.com/pingdotgg/t3code/pull/2288", "t3code#2288"] {
            assert_eq!(score(&fold_search_query(query), &subject), None, "{query}");
        }
    }

    // rankMessageMatches

    #[derive(Clone)]
    struct Hit {
        key: &'static str,
        quality: Option<f64>,
        hits: Option<f64>,
    }

    impl MessageSearchHit for Hit {
        fn quality(&self) -> Option<f64> {
            self.quality
        }
        fn hits(&self) -> Option<f64> {
            self.hits
        }
    }

    fn hit(key: &'static str, quality: f64) -> Hit {
        Hit {
            key,
            quality: Some(quality),
            hits: None,
        }
    }

    fn keys(hits: &[&Hit]) -> Vec<&'static str> {
        hits.iter().map(|hit| hit.key).collect()
    }

    #[test]
    fn palette_search_merges_environments_by_word_match_then_picks_then_quality_and_use() {
        let mut subjects: HashMap<&str, ThreadSearchSubject> = HashMap::from([
            ("a-word", thread("A word")),
            ("a-word-2", thread("A word too")),
            ("b-prefix", thread("B prefix")),
            ("b-recent", active_at("B recent", NOW)),
            (
                "b-picked",
                opened("B picked", opens(NOW - DAY, 1.0, &[("needle", NOW - DAY)])),
            ),
        ]);
        // Environment A sent two whole words, environment B a prefix and two more.
        let matches = vec![
            hit("a-word", 1.0),
            hit("a-word-2", 1.0),
            hit("b-prefix", 0.8),
            hit("b-recent", 1.0),
            hit("b-picked", 0.8),
        ];
        assert_eq!(
            keys(&rank_message_matches(
                &matches,
                |found| subjects.get(found.key),
                "needle",
                NOW,
                RankMessageOptions::default(),
            )),
            vec!["b-picked", "b-recent", "a-word", "a-word-2", "b-prefix"]
        );
        // A palette lists title matches above, so they use up no message rows.
        subjects.insert("c-titled", thread("Needle cleanup"));
        let mut with_titled = vec![hit("c-titled", 1.0)];
        with_titled.extend(matches);
        let ranked = rank_message_matches(
            &with_titled,
            |found| subjects.get(found.key),
            "needle",
            NOW,
            RankMessageOptions {
                without_title_matches: true,
                ..RankMessageOptions::default()
            },
        );
        assert!(!keys(&ranked).contains(&"c-titled"));
    }

    #[test]
    fn palette_search_ranks_a_thread_that_keeps_using_the_word_above_a_passing_mention() {
        // The real case: 21 hits seven weeks back against one this week, opened today.
        let subjects: HashMap<&str, ThreadSearchSubject> = HashMap::from([
            (
                "mention",
                with("Mention", |subject| {
                    subject.activity_at = Some(NOW - 3.0 * DAY);
                    subject.opens = opens(NOW, 1.0, &[]);
                }),
            ),
            ("about", active_at("About it", NOW - 48.0 * DAY)),
        ]);
        let matches = [
            Hit {
                key: "mention",
                quality: Some(1.0),
                hits: Some(1.0),
            },
            Hit {
                key: "about",
                quality: Some(1.0),
                hits: Some(21.0),
            },
        ];
        assert_eq!(
            keys(&rank_message_matches(
                &matches,
                |found| subjects.get(found.key),
                "tailscale",
                NOW,
                RankMessageOptions::default(),
            )),
            vec!["about", "mention"]
        );
    }

    #[test]
    fn palette_search_keeps_matches_inside_words_below_word_matches_however_used() {
        let subjects: HashMap<&str, ThreadSearchSubject> =
            HashMap::from([("busy", busy("Busy", 20.0)), ("quiet", thread("Quiet"))]);
        let matches = [hit("busy", 0.3), hit("quiet", 1.0)];
        assert_eq!(
            keys(&rank_message_matches(
                &matches,
                |found| subjects.get(found.key),
                "rust",
                NOW,
                RankMessageOptions::default(),
            )),
            vec!["quiet", "busy"]
        );
    }

    // rankSearchGroups

    #[test]
    fn palette_search_orders_groups_by_their_best_match_and_keeps_the_given_order_on_ties() {
        let groups = [
            SearchGroup {
                group: "actions",
                items: vec!["Open settings", "New thread"],
            },
            SearchGroup {
                group: "threads",
                items: vec!["Settings sync rewrite", "Thread settings"],
            },
            SearchGroup {
                group: "projects",
                items: vec!["Settings app"],
            },
        ];
        let ranked = rank_search_groups(&groups, |item, typos, _| {
            score_search_terms("settings", &[*item], typos)
        });
        let listed: Vec<(&str, Vec<&str>)> = ranked
            .iter()
            .map(|entry| {
                (
                    *entry.group,
                    entry.ranked.iter().map(|item| *item.item).collect(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            vec![
                ("actions", vec!["Open settings"]),
                ("threads", vec!["Settings sync rewrite", "Thread settings"]),
                ("projects", vec!["Settings app"]),
            ]
        );
    }

    // rankSearchGroups with keywords and picks

    #[test]
    fn palette_search_matches_inside_a_word_only_in_thread_titles() {
        assert_eq!(
            score_search_terms("arch", &["Search project contents"], false),
            None
        );
        let notes = with("Notes", |subject| {
            subject.branch = Some("research-extension-system".to_owned());
        });
        assert_eq!(score("arch", &notes), None);
        let research = thread("Research notes");
        assert_eq!(
            score("arch", &research).map(|found| found.quality),
            Some(0.3)
        );
    }

    #[test]
    fn palette_search_forgives_typos_in_names_but_not_in_hidden_keywords() {
        let groups = [
            SearchGroup {
                group: "actions",
                items: vec![vec!["Open settings", "preferences", "keybindings"]],
            },
            SearchGroup {
                group: "settings",
                items: vec![vec!["Keybindings", "General"]],
            },
        ];
        let ranked = rank_search_groups(&groups, |terms, typos, _| {
            score_search_terms("keybindngs", terms, typos)
        });
        assert_eq!(
            ranked.iter().map(|entry| *entry.group).collect::<Vec<_>>(),
            vec!["settings"]
        );
        assert_eq!(
            score_search_terms("duckdb", &["Search engine", "duckduckgo"], true),
            None
        );
        assert_eq!(
            score_search_terms("rust", &["GitHub sharing", "trusted"], false),
            None
        );
        // Filler words do not make a short query long enough for keyword prefixes.
        assert_eq!(
            score_search_terms("the ci", &["Context window indicator", "circle"], false),
            None
        );
    }

    enum PaletteItem {
        Command(Vec<&'static str>),
        Thread(ThreadSearchSubject),
    }

    /// The TypeScript passes thread matches where `SearchTermsMatch` is typed; `rankSearchGroups`
    /// still reads their picks and whole-word flags.
    enum PaletteMatch<'a> {
        Terms(SearchTermsMatch),
        Thread(ThreadSearchMatch<'a>),
    }

    impl PaletteMatch<'_> {
        fn inner(&self) -> &dyn RankableMatch {
            match self {
                Self::Terms(found) => found,
                Self::Thread(found) => found,
            }
        }
    }

    impl RankableMatch for PaletteMatch<'_> {
        fn score(&self) -> f64 {
            self.inner().score()
        }
        fn quality(&self) -> f64 {
            self.inner().quality()
        }
        fn strong(&self) -> bool {
            self.inner().strong()
        }
        fn picked_at(&self) -> Option<f64> {
            self.inner().picked_at()
        }
        fn picked_exactly(&self) -> bool {
            self.inner().picked_exactly()
        }
        fn group_quality(&self) -> Option<f64> {
            self.inner().group_quality()
        }
        fn whole_words(&self) -> Option<bool> {
            self.inner().whole_words()
        }
    }

    fn rank_command_and_thread(
        command: &[&'static str],
        subject: ThreadSearchSubject,
    ) -> Vec<&'static str> {
        let groups = [
            SearchGroup {
                group: "actions",
                items: vec![PaletteItem::Command(command.to_vec())],
            },
            SearchGroup {
                group: "threads",
                items: vec![PaletteItem::Thread(subject)],
            },
        ];
        rank_search_groups(&groups, |item, typos, _| match item {
            PaletteItem::Command(terms) => {
                score_search_terms("mcp", terms, typos).map(PaletteMatch::Terms)
            }
            PaletteItem::Thread(subject) => score_thread_search(
                "mcp",
                subject,
                NOW,
                ThreadSearchOptions { typos, picks: true },
            )
            .map(PaletteMatch::Thread),
        })
        .iter()
        .map(|entry| *entry.group)
        .collect()
    }

    #[test]
    fn palette_search_lists_a_thread_named_for_the_query_above_a_command_with_it_as_a_keyword() {
        let named = thread("Trim MCP model lists");
        let picked = opened("Trim MCP model lists", opens(NOW, 1.0, &[("mcp", NOW)]));
        assert_eq!(
            rank_command_and_thread(&["Restart agent session", "reload", "mcp"], named.clone()),
            vec!["threads", "actions"]
        );
        // A command named for the query stays first; a pick reorders threads but never moves
        // their group, so one pick for "mcp" does not pass the command.
        assert_eq!(
            rank_command_and_thread(&["Reload MCP servers"], named),
            vec!["actions", "threads"]
        );
        assert_eq!(
            rank_command_and_thread(&["Reload MCP servers"], picked),
            vec!["actions", "threads"]
        );
    }

    // recordThreadOpen

    #[test]
    fn palette_search_decays_the_open_count_merges_quick_reopens_and_keeps_latest_picks() {
        let first = record_thread_open(None, NOW, Some("  Upl "));
        assert_eq!(
            first,
            ThreadOpenStats {
                opened_at: NOW,
                score: 1.0,
                picks: vec![pick("upl", NOW)],
            }
        );
        let reopened = record_thread_open(Some(&first), NOW + 60_000.0, Some("uploadthing"));
        assert_eq!(
            reopened,
            ThreadOpenStats {
                opened_at: NOW,
                score: 1.0,
                picks: vec![pick("uploadthing", NOW + 60_000.0), pick("upl", NOW)],
            }
        );
        let long = "x".repeat(50);
        let later = record_thread_open(
            Some(&reopened),
            NOW + SEARCH_RECENCY_HALF_LIFE_MS,
            Some(&long),
        );
        assert_eq!(later.score, 1.5);
        assert_eq!(
            later
                .picks
                .iter()
                .map(|entry| entry.query.clone())
                .collect::<Vec<_>>(),
            vec!["x".repeat(32), "uploadthing".to_owned(), "upl".to_owned()]
        );
        let repicked = record_thread_open(Some(&later), later.opened_at + DAY, Some("upl"));
        assert_eq!(
            repicked.picks,
            vec![
                pick("upl", later.opened_at + DAY),
                pick(&"x".repeat(32), later.opened_at),
                pick("uploadthing", NOW + 60_000.0),
            ]
        );
    }

    #[test]
    fn palette_search_drops_picks_that_no_longer_count_when_the_thread_is_opened_again() {
        let stats = ThreadOpenStats {
            opened_at: NOW - 30.0 * DAY,
            score: 1.0,
            picks: vec![pick("old", NOW - 30.0 * DAY)],
        };
        assert_eq!(
            record_thread_open(Some(&stats), NOW, Some("new")).picks,
            vec![pick("new", NOW)]
        );
    }

    #[test]
    fn palette_search_does_not_renew_a_querys_pick_when_the_thread_is_picked_for_another_one() {
        let deploy = [
            opened(
                "Deploy notes",
                opens(NOW, 2.0, &[("scripts", NOW), ("deploy", NOW - 60.0 * DAY)]),
            ),
            opened(
                "Deploy timeout",
                opens(NOW - DAY, 1.0, &[("deploy", NOW - DAY)]),
            ),
        ];
        assert_eq!(
            rank_titles("deploy", &deploy),
            titles(&["Deploy timeout", "Deploy notes"])
        );
    }

    // findSearchTokenRanges

    #[test]
    fn palette_search_maps_folded_matches_back_to_the_source_text_and_skips_short_tokens() {
        let text = "Le Caf\u{e9} r\u{e9}sum\u{e9} ci";
        assert_eq!(
            find_search_token_ranges(text, "CAFE resume ci"),
            vec![range(3, 7), range(8, 14)]
        );
    }

    #[test]
    fn palette_search_highlights_a_three_letter_token_only_where_it_starts_a_word() {
        assert_eq!(
            find_search_token_ranges("drafts, enableFTS", "fts"),
            vec![range(14, 17)]
        );
        assert_eq!(
            find_search_token_ranges("Open handlers.ts", ".ts"),
            vec![range(13, 16)]
        );
    }

    // scoreMessageMatch

    #[test]
    fn palette_search_needs_short_words_at_a_word_start_and_ranks_inside_words_lower() {
        let text = format!(
            "Saved the drafts. {}Then enableFTS and Enable FTS.",
            "More notes. ".repeat(40)
        );
        let fts = score_message_match(&text, "fts").unwrap();
        assert_eq!(fts.quality, 1.0);
        assert!(utf16_slice(&text, fts.offset).starts_with("FTS and"));
        assert_eq!(score_message_match("saved two drafts", "fts"), None);
        assert_eq!(
            score_message_match("We trust the build", "rust"),
            message(0.3, 4)
        );
        assert_eq!(
            score_message_match("Rust and trust", "rust"),
            message(1.0, 0)
        );
        assert_eq!(
            score_message_match("Use the sidebar", "\"sidebar\""),
            message(1.0, 8)
        );
        for (text, query, expected) in [
            ("model mode mode", "mode", message(1.0, 6)),
            ("xmode model models", "mode", message(0.8, 6)),
            ("model models", "mode", message(0.8, 0)),
            ("xmode ymode", "mode", message(0.3, 1)),
            ("mode mode", "mode", message(1.0, 0)),
            ("fts fts", "fts", message(1.0, 0)),
            ("the theme", "he", None),
            ("he theme", "he", message(1.0, 0)),
            ("notes", "", message(1.0, 0)),
            ("", "notes", None),
            ("same same same", "same same", message(1.25, 0)),
            ("7cafe52bb8 cafe cafe", "cafe", message(1.0, 11)),
            ("7cafe52bb8 7cafe52bb8", "7cafe52", message(1.0, 0)),
            ("明天部署部署到生产环境", "部署", message(1.0, 2)),
            ("gannet\u{2019}s gannet's", "gannet's", message(1.0, 9)),
            (
                "gannet's gannet\u{2019}s",
                "gannet\u{2019}s",
                message(1.0, 0),
            ),
        ] {
            assert_eq!(
                score_message_match(text, query),
                expected,
                "{query} in {text}"
            );
        }
        // Words written together as typed rank above the same words apart, and the snippet
        // starts where they are together.
        let together = "Run the tests, then vp run dev to check";
        assert_eq!(
            score_message_match(together, "vp run dev"),
            message(1.25, utf16_index_of(together, "vp run dev"))
        );
        // Near each other ranks above far apart.
        assert_eq!(
            quality_of("dev notes: vp is slow, run it", "vp run dev"),
            Some(1.1)
        );
        let far = format!(
            "run the tests. {}Then dev mode, then vp",
            "More notes. ".repeat(10)
        );
        assert_eq!(quality_of(&far, "vp run dev"), Some(1.0));
        assert_eq!(
            quality_of("I don\u{2019}t know why", "don't know"),
            Some(1.25)
        );
        assert_eq!(
            quality_of("Le Caf\u{e9} open late", "cafe open"),
            Some(1.25)
        );
        assert_eq!(
            quality_of("The cafe open late", "caf\u{e9} open"),
            Some(1.25)
        );
        // The snippet starts where the words meet, not at an early one.
        let phrase = format!(
            "The plan. {}Since the last fix, the sidebar works",
            "More notes. ".repeat(10)
        );
        assert_eq!(
            offset_of(&phrase, "fix the sidebar"),
            Some(utf16_index_of(&phrase, "fix,"))
        );
        let apart = format!(
            "The lakebed app. {}Lakebed page perf is slow",
            "Notes. ".repeat(30)
        );
        let offset = offset_of(&apart, "lakebed perf").unwrap();
        assert!(utf16_slice(&apart, offset).starts_with("Lakebed page"));
        // Only where a word counts: not "fix" in "prefix".
        let prefix = format!("fix {}prefix has CI", "unrelated words ".repeat(40));
        assert_eq!(offset_of(&prefix, "fix ci"), Some(0));
        // A commit SHA is one word: "cafe" inside one does not match, its start does.
        assert_eq!(score_message_match("see commit 7cafe52bb8", "cafe"), None);
        assert_eq!(
            score_message_match("see commit 7cafe52bb8", "7cafe52"),
            message(1.0, 11)
        );
        assert_eq!(quality_of("7cafe52bb8, then the cafe", "cafe"), Some(1.0));
        // A whole word beats a word prefix: "mode" prefers "mode" over "model".
        assert_eq!(quality_of("model settings", "mode"), Some(0.8));
        assert_eq!(
            score_message_match("The model and the mode switch", "mode"),
            message(1.0, 18)
        );
        assert_eq!(quality_of("v12rc build", "rc"), Some(1.0));
        assert_eq!(quality_of("Fix the CLIAdapter state", "ada"), Some(0.8));
        // Words too short for the index must start a word too.
        assert_eq!(
            score_message_match("Switch off the connection", "switch on"),
            None
        );
        assert_eq!(
            score_message_match("Upgrade pnpm 512 today", "pnpm 12"),
            None
        );
        assert_eq!(quality_of("Upgrade to pnpm12 today", "pnpm 12"), Some(1.0));
        // A word too short to search only narrows, so typing the next word ("nvme s") does not
        // reorder results; written together still counts.
        assert_eq!(quality_of("Fix circle rendering", "fix ci"), Some(1.0));
        assert_eq!(quality_of("Fix CI failures", "fix ci"), Some(1.25));
        assert_eq!(quality_of("Upgrade pnpm 123 today", "pnpm 12"), Some(1.0));
        assert_eq!(quality_of("Rename the file to index.ts", ".ts"), Some(1.0));
    }

    #[test]
    fn palette_search_finds_words_through_case_and_accents_also_after_letters_inside_a_word() {
        assert_eq!(
            offset_of("This addresses R\u{e9}sum\u{e9} indexing", "res"),
            Some(15)
        );
        assert_eq!(
            score_message_match("Le CAF\u{c9} ouvert", "cafe"),
            message(1.0, 3)
        );
        // An accented whole word beats a plain prefix earlier on.
        assert_eq!(
            score_message_match("The cafeteria, then the Caf\u{e9}", "cafe"),
            message(1.0, 24)
        );
        assert_eq!(
            score_message_match("I presume this. R\u{e9}sum\u{e9} indexing", "resume"),
            message(1.0, 16)
        );
        assert_eq!(offset_of("明天部署到生产环境", "部署"), Some(2));
        // Vietnamese and combining accents fold too.
        assert_eq!(
            offset_of("Properties: ti\u{1ebf}ng Vi\u{1ec7}t support", "tie"),
            Some(12)
        );
        assert_eq!(
            offset_of("Properties: tie\u{301}ng support", "tie"),
            Some(12)
        );
        // A letter that grows when lowercased does not shift later offsets.
        assert_eq!(offset_of("\u{130} Enable fts and model", "fts"), Some(9));
        assert_eq!(
            quality_of("\u{130} Enable fts and model", "model"),
            Some(1.0)
        );
        assert_eq!(
            score_message_match("Trip to \u{130}stanbul", "\u{130}stanbul"),
            message(1.0, 8)
        );
        for (text, query, expected) in [
            (
                "\u{130} cafeteria Caf\u{e9} CAF\u{c9}",
                "cafe",
                message(1.0, 12),
            ),
            ("Caf\u{e9} cafe", "cafe", message(1.0, 5)),
            ("\u{130} Caf\u{e9} Caf\u{e9}", "caf\u{e9}", message(1.0, 2)),
            (
                "\u{130} R\u{e9}sum\u{e9} R\u{e9}sum\u{e9}",
                "resume",
                message(1.0, 2),
            ),
            (
                "\u{130} r\u{e9}sum\u{e9}prefix r\u{e9}sum\u{e9}",
                "resume",
                message(1.0, 15),
            ),
        ] {
            assert_eq!(
                score_message_match(text, query),
                expected,
                "{query} in {text}"
            );
        }
    }

    // Additions beyond the TypeScript file, for exports its tests reach only indirectly.

    #[test]
    fn palette_search_splits_text_at_ranges_and_labels_hints() {
        assert_eq!(
            split_search_text("Fix sidebar lag", &[range(4, 11)]),
            vec![
                SearchTextPart {
                    text: "Fix ".to_owned(),
                    highlighted: false,
                    start: 0,
                },
                SearchTextPart {
                    text: "sidebar".to_owned(),
                    highlighted: true,
                    start: 4,
                },
                SearchTextPart {
                    text: " lag".to_owned(),
                    highlighted: false,
                    start: 11,
                },
            ]
        );
        assert_eq!(
            split_search_text("", &[]),
            vec![SearchTextPart {
                text: String::new(),
                highlighted: false,
                start: 0,
            }]
        );
        assert_eq!(
            search_match_hint_label(SearchMatchHintField::PullRequest),
            "PR"
        );
        assert_eq!(
            search_match_hint_label(SearchMatchHintField::Reference),
            "ID or link"
        );
        assert_eq!(
            message_search_tokens("\u{201C}Fix CI \u{2019}s\u{201D}"),
            MessageSearchTokens {
                long: vec!["fix".to_owned()],
                short: vec!["ci".to_owned(), "'s".to_owned()],
                words: vec!["fix".to_owned(), "ci".to_owned(), "'s".to_owned()],
            }
        );
        assert_eq!(message_phrase("single"), None);
        assert_eq!(
            message_phrase("vp run").and_then(|phrase| phrase.exec("x VP\t run")),
            Some(2)
        );
        assert_eq!(
            message_phrase("vp run").and_then(|phrase| phrase.exec("xvp run")),
            None
        );
        let used = with("Used", |subject| {
            subject.activity_at = Some(5.0);
            subject.opens = opens(7.0, 1.0, &[]);
        });
        assert_eq!(thread_recent_use(&used), 7.0);
    }
}
