use std::collections::HashMap;

use crate::model_search::{ModelPickerSearchableModel, rank_model_picker_search};
use crate::search_ranking::{is_js_whitespace, js_trim};

const COMPOSER_MODEL_MENTION_LIMIT: usize = 8;

fn collapse_runs(text: &str, separators: &[char], replacement: char) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for character in text.chars() {
        if separators.contains(&character) {
            if !in_run {
                out.push(replacement);
                in_run = true;
            }
        } else {
            out.push(character);
            in_run = false;
        }
    }
    out
}

fn mention_search_queries(query: &str) -> Vec<String> {
    let spaced_raw = collapse_runs(query, &[':', '/'], ' ');
    let spaced = js_trim(&spaced_raw).to_owned();
    let unhyphenated_raw = collapse_runs(&spaced, &['-'], ' ');
    let unhyphenated = js_trim(&unhyphenated_raw).to_owned();
    let compact: String = unhyphenated
        .chars()
        .filter(|character| !is_js_whitespace(*character))
        .collect();
    if compact.encode_utf16().count() < 2 {
        return Vec::new();
    }
    if unhyphenated == spaced {
        vec![spaced]
    } else {
        vec![spaced, unhyphenated]
    }
}

fn contains_token(haystack: &str, token: &str) -> bool {
    if token.is_empty() {
        return true;
    }
    let mut search_from = 0usize;
    while search_from <= haystack.len() {
        let Some(relative) = haystack
            .get(search_from..)
            .and_then(|rest| rest.find(token))
        else {
            break;
        };
        let at = search_from + relative;
        if at == 0 {
            return true;
        }
        if let Some(previous) = haystack
            .get(..at)
            .and_then(|before| before.chars().next_back())
            && !(previous.is_alphabetic() || previous.is_numeric())
        {
            return true;
        }
        let step = haystack
            .get(at..)
            .and_then(|rest| rest.chars().next())
            .map_or(1, char::len_utf8);
        search_from = at + step;
    }
    false
}

pub fn rank_composer_model_mentions<'a, T, F>(
    candidates: &'a [T],
    query: &str,
    to_searchable: F,
) -> Vec<&'a T>
where
    F: Fn(&T) -> ModelPickerSearchableModel,
{
    for words in mention_search_queries(query) {
        let lowered = words.to_lowercase();
        let tokens: Vec<&str> = lowered
            .split(is_js_whitespace)
            .filter(|token| !token.is_empty())
            .collect();
        let literal: Vec<&'a T> = candidates
            .iter()
            .filter(|candidate| {
                let model = to_searchable(candidate);
                let haystack = [
                    model.name.as_str(),
                    model.short_name.as_deref().unwrap_or(""),
                    model.sub_provider.as_deref().unwrap_or(""),
                    model.driver_kind.as_str(),
                    model.provider_display_name.as_str(),
                ]
                .join(" ")
                .to_lowercase();
                tokens.iter().all(|token| contains_token(&haystack, token))
            })
            .collect();
        let ranked =
            rank_model_picker_search(&literal, &words, |candidate| to_searchable(candidate));
        if !ranked.is_empty() {
            return ranked
                .into_iter()
                .copied()
                .take(COMPOSER_MODEL_MENTION_LIMIT)
                .collect();
        }
    }
    Vec::new()
}

/// `"model:<instance_id>/<model>"` — no `@`, which the editor would turn into a file chip.
pub fn format_composer_model_mention(instance_id: &str, model: &str) -> String {
    format!("model:{instance_id}/{model}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerModelMentionOccurrence {
    /// `instanceId`
    pub instance_id: String,
    pub model: String,
    pub source: String,
    /// UTF-16 code unit offset, as in JavaScript.
    pub start: usize,
    /// UTF-16 code unit offset, as in JavaScript.
    pub end: usize,
}

fn trim_model_slug(slug: &str) -> String {
    let mut characters: Vec<char> = slug.chars().collect();
    let close_paren = slug.matches(')').count() as i64;
    let open_paren = slug.matches('(').count() as i64;
    let close_bracket = slug.matches(']').count() as i64;
    let open_bracket = slug.matches('[').count() as i64;
    let mut unmatched: HashMap<char, i64> = HashMap::new();
    while let Some(&last) = characters.last() {
        if ".;:!?".contains(last) {
            characters.pop();
            continue;
        }
        let base_excess = match last {
            ')' => close_paren - open_paren,
            ']' => close_bracket - open_bracket,
            _ => break,
        };
        let excess = unmatched.get(&last).copied().unwrap_or(base_excess);
        if excess <= 0 {
            break;
        }
        unmatched.insert(last, excess - 1);
        characters.pop();
    }
    characters.into_iter().collect()
}

fn match_mention_at(text: &str, at: usize) -> Option<(usize, &str, String)> {
    let after = text.get(at.checked_add(6)?..)?;
    let bytes = after.as_bytes();
    let first = *bytes.first()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut instance_end = 1usize;
    while let Some(&byte) = bytes.get(instance_end) {
        if byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-' {
            instance_end += 1;
        } else {
            break;
        }
    }
    if bytes.get(instance_end) != Some(&b'/') {
        return None;
    }
    let instance = after.get(..instance_end)?;
    let slug_start = instance_end + 1;
    let slug_rest = after.get(slug_start..)?;
    let mut slug_len = 0usize;
    for character in slug_rest.chars() {
        if is_js_whitespace(character) || matches!(character, ',' | '"' | '\'') {
            break;
        }
        slug_len += character.len_utf8();
    }
    if slug_len == 0 {
        return None;
    }
    let raw_slug = slug_rest.get(..slug_len)?;
    let trimmed = trim_model_slug(raw_slug);
    let raw_end = at + 6 + slug_start + slug_len;
    Some((raw_end, instance, trimmed))
}

pub fn collect_composer_model_mentions(text: &str) -> Vec<ComposerModelMentionOccurrence> {
    if !text.contains("model:") {
        return Vec::new();
    }
    let mut occurrences = Vec::new();
    let mut at = 0usize;
    let mut utf16_pos = 0usize;
    while at < text.len() {
        let preceding_ok = if at == 0 {
            true
        } else {
            text.get(..at)
                .and_then(|before| before.chars().next_back())
                .is_some_and(|previous| {
                    is_js_whitespace(previous) || matches!(previous, ',' | '(' | '[' | '"' | '\'')
                })
        };
        if preceding_ok
            && text
                .get(at..)
                .is_some_and(|rest| rest.starts_with("model:"))
            && let Some((raw_end, instance, trimmed)) = match_mention_at(text, at)
        {
            if !trimmed.is_empty() {
                let source = format!("model:{instance}/{trimmed}");
                let start = utf16_pos;
                let end = start + source.encode_utf16().count();
                occurrences.push(ComposerModelMentionOccurrence {
                    instance_id: instance.to_owned(),
                    model: trimmed,
                    source,
                    start,
                    end,
                });
            }
            let consumed = text
                .get(at..raw_end)
                .map_or(0, |slice| slice.encode_utf16().count());
            utf16_pos += consumed;
            at = raw_end;
            continue;
        }
        let Some(character) = text.get(at..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        at += character.len_utf8();
        utf16_pos += character.len_utf16();
    }
    occurrences
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    type Candidate = (String, ModelPickerSearchableModel);

    fn candidate(
        id: &str,
        name: &str,
        driver: &str,
        provider: &str,
        sub_provider: Option<&str>,
    ) -> Candidate {
        (
            id.to_owned(),
            ModelPickerSearchableModel {
                driver_kind: driver.to_owned(),
                provider_display_name: provider.to_owned(),
                name: name.to_owned(),
                slug: None,
                short_name: None,
                sub_provider: sub_provider.map(str::to_owned),
                is_favorite: false,
            },
        )
    }

    fn rank_ids(candidates: &[Candidate], query: &str) -> Vec<String> {
        rank_composer_model_mentions(candidates, query, |item| item.1.clone())
            .into_iter()
            .map(|item| item.0.clone())
            .collect()
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn tuples(text: &str) -> Vec<(String, String, String, usize, usize)> {
        collect_composer_model_mentions(text)
            .into_iter()
            .map(|item| {
                (
                    item.instance_id,
                    item.model,
                    item.source,
                    item.start,
                    item.end,
                )
            })
            .collect()
    }

    fn occurrence(
        instance: &str,
        model: &str,
        source: &str,
        start: usize,
        end: usize,
    ) -> (String, String, String, usize, usize) {
        (
            instance.to_owned(),
            model.to_owned(),
            source.to_owned(),
            start,
            end,
        )
    }

    #[test]
    fn ranks_composer_model_mentions() {
        let candidates = vec![
            candidate("traex:gpt", "GPT-6.1", "codex", "Traex", None),
            candidate(
                "opencode:traex-gpt",
                "GPT-6.1",
                "opencode",
                "OpenCode",
                Some("Traex"),
            ),
            candidate(
                "opencode:opus",
                "Claude Opus 5.5",
                "opencode",
                "OpenCode",
                Some("Anthropic"),
            ),
            candidate(
                "claude:opus",
                "Claude Opus 5.5",
                "claudeAgent",
                "Claude",
                None,
            ),
        ];
        for query in ["", "-", "---", ":/-/:"] {
            assert_eq!(
                rank_ids(&candidates, query),
                Vec::<String>::new(),
                "{query:?}"
            );
        }
        assert_eq!(
            rank_ids(&candidates, "gpt"),
            strings(&["traex:gpt", "opencode:traex-gpt"])
        );
        assert_eq!(
            rank_ids(&candidates, "gpt-6.1"),
            strings(&["traex:gpt", "opencode:traex-gpt"])
        );
        for query in ["opencode:traex", "opencode/gpt", "opencode-gpt"] {
            assert_eq!(
                rank_ids(&candidates, query),
                strings(&["opencode:traex-gpt"]),
                "{query:?}"
            );
        }
        for query in ["src", "g", "agent", "pus", "undefined"] {
            assert_eq!(
                rank_ids(&candidates, query),
                Vec::<String>::new(),
                "{query:?}"
            );
        }
        for query in ["opus", "claude", "OPUS 5.5"] {
            assert_eq!(
                rank_ids(&candidates, query),
                strings(&["opencode:opus", "claude:opus"]),
                "{query:?}"
            );
        }
        assert_eq!(
            rank_ids(&candidates, "op"),
            strings(&["opencode:opus", "claude:opus", "opencode:traex-gpt"])
        );

        let many: Vec<Candidate> = (0..12)
            .map(|index| {
                candidate(
                    &format!("m{index}"),
                    &format!("Opus {index}"),
                    "claudeAgent",
                    "Claude",
                    None,
                )
            })
            .collect();
        assert_eq!(
            rank_ids(&many, "opus"),
            strings(&["m0", "m1", "m2", "m3", "m4", "m5", "m6", "m7"])
        );
        assert_eq!(
            format_composer_model_mention("opencode", "anthropic/opus"),
            "model:opencode/anthropic/opus"
        );
    }

    #[test]
    fn collects_composer_model_mentions() {
        assert_eq!(
            tuples("use model:opencode/anthropic/opus, then model:codex/gpt-5.4."),
            vec![
                occurrence(
                    "opencode",
                    "anthropic/opus",
                    "model:opencode/anthropic/opus",
                    4,
                    33,
                ),
                occurrence("codex", "gpt-5.4", "model:codex/gpt-5.4", 40, 59,),
            ]
        );
        assert_eq!(
            tuples("(model:codex/gpt-6.1)."),
            vec![occurrence("codex", "gpt-6.1", "model:codex/gpt-6.1", 1, 20,)]
        );
        assert_eq!(
            tuples("\"model:codex/gpt-6.1\""),
            vec![occurrence("codex", "gpt-6.1", "model:codex/gpt-6.1", 1, 20,)]
        );
        assert_eq!(
            tuples("model:codex/gpt-6.1,model:claudeAgent/sonnet"),
            vec![
                occurrence("codex", "gpt-6.1", "model:codex/gpt-6.1", 0, 19),
                occurrence("claudeAgent", "sonnet", "model:claudeAgent/sonnet", 20, 44,),
            ]
        );
        assert_eq!(
            tuples("model:codex/gpt-6.1's output"),
            vec![occurrence("codex", "gpt-6.1", "model:codex/gpt-6.1", 0, 19,)]
        );
        assert_eq!(
            tuples("model:opencode/foo(bar)"),
            vec![occurrence(
                "opencode",
                "foo(bar)",
                "model:opencode/foo(bar)",
                0,
                23,
            )]
        );
        assert_eq!(
            tuples("(model:codex/GPT-6.1-Sol[1m])."),
            vec![occurrence(
                "codex",
                "GPT-6.1-Sol[1m]",
                "model:codex/GPT-6.1-Sol[1m]",
                1,
                28,
            )]
        );
        let long_closing = format!("model:codex/gpt-6.1{}", ")".repeat(128));
        assert_eq!(
            tuples(&long_closing),
            vec![occurrence("codex", "gpt-6.1", "model:codex/gpt-6.1", 0, 19,)]
        );
        for text in [
            "remodel:codex/gpt",
            "model:codex",
            "model:/gpt",
            "model:codex/.",
            "model:1x/gpt",
        ] {
            assert_eq!(tuples(text), Vec::new(), "{text:?}");
        }
        assert_eq!(
            tuples("😀 model:codex/gpt-5"),
            vec![occurrence("codex", "gpt-5", "model:codex/gpt-5", 3, 20,)]
        );
        assert_eq!(
            tuples("[model:codex/a]]"),
            vec![occurrence("codex", "a", "model:codex/a", 1, 14)]
        );
        assert_eq!(
            tuples("x\tmodel:a_b-c/d?!"),
            vec![occurrence("a_b-c", "d", "model:a_b-c/d", 2, 15,)]
        );
        assert_eq!(
            tuples("model:codex/foo)(bar)"),
            vec![occurrence(
                "codex",
                "foo)(bar",
                "model:codex/foo)(bar",
                0,
                20,
            )]
        );
    }
}
