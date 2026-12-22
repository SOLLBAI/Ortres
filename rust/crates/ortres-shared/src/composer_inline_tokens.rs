//! File links in message text, from `packages/shared/src/composerInlineTokens.ts`. Only
//! `composerFileLinksToPlainText` is ported.

use crate::codex_file_citations::safe_decode_uri_component;
use crate::composer_trigger::{
    composer_file_link_basename, encode_markdown_link_destination, needs_dot_slash_prefix,
};
use crate::js_text::is_js_space;

const MAX_FILE_LINK_LABEL_LENGTH: usize = 512;

/// `composerFileLinkPath`: drops only a `./` that serializing the path adds.
fn composer_file_link_path(encoded_destination: &str, decoded_path: String) -> String {
    let (Some(encoded), Some(bare)) = (
        encoded_destination.strip_prefix("./"),
        decoded_path.strip_prefix("./"),
    ) else {
        return decoded_path;
    };
    if needs_dot_slash_prefix(bare) && encode_markdown_link_destination(bare) == encoded {
        bare.to_owned()
    } else {
        decoded_path
    }
}

fn has_external_scheme(path: &str) -> bool {
    let Some((scheme, rest)) = path.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let is_scheme = chars.next().is_some_and(|ch| ch.is_ascii_alphabetic())
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '.' | '-'));
    let is_drive = scheme.len() == 1 && rest.starts_with(['/', '\\']);
    is_scheme && !is_drive
}

/// The file name and length of the link that starts `text`, when the composer reads it as one.
fn leading_file_link(text: &str) -> Option<(String, usize)> {
    let mut label = String::new();
    let mut chars = text.char_indices().skip(1);
    let mut parts = 0;
    let label_end = loop {
        match chars.next()? {
            (index, ']') => break index,
            (_, '\\') => label.push(chars.next().filter(|(_, ch)| *ch != '\n')?.1),
            (_, ch) => label.push(ch),
        }
        parts += 1;
        if parts > MAX_FILE_LINK_LABEL_LENGTH {
            return None;
        }
    };
    let rest = text[label_end + 1..].strip_prefix('(')?;
    let length = rest.find(|ch: char| ch == ')' || is_js_space(ch))?;
    let destination = &rest[..length];
    let after = rest[length..].strip_prefix(')')?;
    if destination.is_empty() || !after.chars().next().is_none_or(is_js_space) {
        return None;
    }
    let path = composer_file_link_path(destination, safe_decode_uri_component(destination));
    if has_external_scheme(&path) || composer_file_link_basename(&path) != label {
        return None;
    }
    Some((label, text.len() - after.len()))
}

/// `composerFileLinksToPlainText`: shows each file link by its file name.
pub fn composer_file_links_to_plain_text(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    let mut starts_word = true;
    while let Some(ch) = rest.chars().next() {
        if starts_word
            && ch == '['
            && let Some((name, length)) = leading_file_link(rest)
        {
            result.push_str(&name);
            rest = &rest[length..];
            starts_word = false;
            continue;
        }
        result.push(ch);
        starts_word = is_js_space(ch);
        rest = &rest[ch.len_utf8()..];
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composer_trigger::serialize_composer_file_link;

    #[test]
    fn shows_file_links_by_name_and_leaves_other_links() {
        for path in [
            "src/a_b.ts",
            "docs/My File (draft).md",
            "C#/Program.cs",
            "C:\\r\\a.ts",
        ] {
            let link = serialize_composer_file_link(path);
            let name = composer_file_link_basename(path);
            assert_eq!(
                composer_file_links_to_plain_text(&format!("Đọc {link} rồi {link}")),
                format!("Đọc {name} rồi {name}")
            );
        }
        for text in [
            "see [docs](https://example.com/docs)",
            "[other](src/a.ts) x",
            "x[a.ts](src/a.ts)",
            "[a.ts](src/a.ts).",
            "[a.ts",
        ] {
            assert_eq!(composer_file_links_to_plain_text(text), text);
        }
    }
}
