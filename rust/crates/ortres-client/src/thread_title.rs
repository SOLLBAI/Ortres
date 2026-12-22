//! The title a new message suggests for its thread, from
//! `packages/client-runtime/src/operations/threadTitle.ts`. Context references are not ported:
//! this client does not write any.

use crate::composer_model_mentions::collect_composer_model_mentions;
use ortres_shared::assistant_citations::assistant_citations_to_plain_text;
use ortres_shared::composer_inline_tokens::composer_file_links_to_plain_text;
use ortres_shared::js_text::is_js_space;
use ortres_shared::palette_search::nfc;
use ortres_shared::string::truncate;

const TITLE_MAX_LENGTH: usize = 50;

fn normalize_title_seed(value: &str) -> String {
    let plain = assistant_citations_to_plain_text(value);
    let words: Vec<&str> = plain
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .collect();
    nfc(&words.join(" "))
}

fn model_mentions_as_slugs(value: &str) -> String {
    let mentions = collect_composer_model_mentions(value);
    if mentions.is_empty() {
        return value.to_owned();
    }
    let units: Vec<u16> = value.encode_utf16().collect();
    let slice = |start: usize, end: usize| {
        String::from_utf16_lossy(units.get(start..end).unwrap_or_default())
    };
    let mut result = String::with_capacity(value.len());
    let mut cursor = 0;
    for mention in mentions {
        result.push_str(&slice(cursor, mention.start));
        result.push_str(&mention.model);
        cursor = mention.end;
    }
    result + &slice(cursor, units.len())
}

/// `threadTitleTextFromPrompt`
pub fn thread_title_text_from_prompt(value: &str) -> String {
    normalize_title_seed(&model_mentions_as_slugs(
        &composer_file_links_to_plain_text(value),
    ))
}

/// `deriveThreadTitleSeed`. `attachments` are `(is an image, name)`.
pub fn derive_thread_title_seed(text: &str, attachments: &[(bool, &str)]) -> String {
    let text = thread_title_text_from_prompt(text);
    if !text.is_empty() {
        return truncate(&text, TITLE_MAX_LENGTH);
    }
    match attachments.iter().filter(|(image, _)| *image).count() {
        0 => {}
        1 => return "Attached image".to_owned(),
        _ => return "Attached images".to_owned(),
    }
    let name = attachments
        .first()
        .map(|(_, name)| normalize_title_seed(name))
        .unwrap_or_default();
    if name.is_empty() {
        "New thread".to_owned()
    } else {
        truncate(&format!("File: {name}"), TITLE_MAX_LENGTH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_mentioned_model_by_its_slug_without_the_reference_syntax() {
        assert_eq!(
            thread_title_text_from_prompt("Delegate to model:codex/gpt-6.1-sol and report back"),
            "Delegate to gpt-6.1-sol and report back"
        );
        assert_eq!(
            thread_title_text_from_prompt(
                "model:opencode/anthropic/opus, then model:codex/gpt-5.4."
            ),
            "anthropic/opus, then gpt-5.4."
        );
    }

    #[test]
    fn composes_nfd_macos_paths_mentioned_in_the_prompt() {
        assert_eq!(
            thread_title_text_from_prompt("Read @\u{1109}\u{1175}\u{110b}\u{1161}\u{11ab}/a.txt"),
            "Read @\u{c2dc}\u{c548}/a.txt"
        );
    }

    #[test]
    fn falls_back_to_the_attachments() {
        let long = "ă".repeat(60);
        assert_eq!(
            derive_thread_title_seed(&long, &[]),
            format!("{}...", "ă".repeat(50))
        );
        assert_eq!(
            derive_thread_title_seed(" ", &[(true, "a.png")]),
            "Attached image"
        );
        assert_eq!(
            derive_thread_title_seed("", &[(false, "a.txt"), (true, "b"), (true, "c")]),
            "Attached images"
        );
        assert_eq!(
            derive_thread_title_seed("", &[(false, "a.txt")]),
            "File: a.txt"
        );
        assert_eq!(derive_thread_title_seed("", &[]), "New thread");
    }
}
