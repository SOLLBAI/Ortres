//! Fenced code block helpers, from
//! `apps/web/src/components/chat/MarkdownCodeBlock.logic.ts` and `apps/web/src/markdown-clipboard.ts`.

const CODE_FENCE_LANGUAGE_PREFIX: &str = "language-";
const FENCE_TITLE_ATTR_PREFIXES: [&str; 3] = ["title=", "filename=", "file="];

pub fn highlighter_language_of(language: &str) -> String {
    if language == "gitignore" {
        "ini".to_owned()
    } else {
        language.to_owned()
    }
}

/// `extractFenceLanguage`
pub fn extract_fence_language(class_name: Option<&str>) -> String {
    let language = class_name
        .unwrap_or_default()
        .split_whitespace()
        .find_map(|token| token.strip_prefix(CODE_FENCE_LANGUAGE_PREFIX))
        .unwrap_or("text");
    highlighter_language_of(language)
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    if (value.starts_with('"') && value.ends_with('"') && value.len() >= 2)
        || (value.starts_with('\'') && value.ends_with('\'') && value.len() >= 2)
    {
        value[1..value.len() - 1].to_owned()
    } else {
        value.to_owned()
    }
}

fn looks_like_file_name(token: &str) -> bool {
    let Some((stem, extension)) = token.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty()
        || extension.is_empty()
        || !extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return false;
    }
    let mut chars = stem.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_alphanumeric() || first == '_' || first == '@') {
        return false;
    }
    chars.all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '@' | '.' | '/'))
}

/// `extractFenceTitle`
pub fn extract_fence_title(meta: Option<&str>) -> Option<String> {
    let meta = meta.filter(|meta| !meta.is_empty())?;
    for token in meta.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if let Some(prefix) = FENCE_TITLE_ATTR_PREFIXES
            .iter()
            .find(|prefix| lower.starts_with(*prefix))
        {
            let value = &token[prefix.len()..];
            let title = unquote(value);
            if !title.is_empty() {
                return Some(title);
            }
        }
    }
    meta.split_whitespace()
        .find(|token| looks_like_file_name(token))
        .map(str::to_owned)
}

/// `extractPreCodeMeta`
pub fn normalize_code_meta(meta: Option<&str>) -> Option<String> {
    meta.map(str::trim)
        .filter(|meta| !meta.is_empty())
        .map(str::to_owned)
}

/// `createHighlightCacheKey`
pub fn create_highlight_cache_key(code: &str, language: &str, theme_name: &str) -> String {
    let language_length = language.encode_utf16().count();
    format!("{language_length}:{language}:{theme_name}:{code}")
}

/// `estimateHighlightedSize`
pub fn estimate_highlighted_size(html_length: usize, cache_key_length: usize) -> usize {
    (cache_key_length + html_length) * 2
}

/// The title shown above a code block: its fence title, or its language.
pub fn code_block_heading(language: Option<&str>, meta: Option<&str>) -> String {
    if let Some(title) = extract_fence_title(meta) {
        return title;
    }
    let language = language.unwrap_or("text");
    if language.is_empty() {
        "text".to_owned()
    } else {
        language.to_owned()
    }
}

/// `codeFenceFor` from `markdown-clipboard.ts`.
pub fn code_fence_for(code: &str) -> String {
    let mut longest = 0;
    let mut current = 0;
    for byte in code.bytes() {
        if byte == b'`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

/// `serializeCodeBlockToMarkdown`
pub fn serialize_code_block_to_markdown(source: &str, language: Option<&str>) -> String {
    let code = source.strip_suffix('\n').unwrap_or(source);
    let fence = code_fence_for(code);
    format!(
        "{fence}{}\n{code}\n{fence}\n\n",
        language.unwrap_or_default()
    )
}

/// What the copy button puts on the clipboard for a fenced code block: Markdown when the block
/// has a language, otherwise the plain source without the trailing newline.
pub fn code_block_copy_payload(source: &str, language: Option<&str>) -> String {
    match language {
        Some(language) if !language.is_empty() => {
            serialize_code_block_to_markdown(source, Some(language))
        }
        _ => source.strip_suffix('\n').unwrap_or(source).to_owned(),
    }
}

/// `wrapInlineCode`
pub fn wrap_inline_code(code: &str) -> String {
    let mut longest = 0;
    let mut current = 0;
    for byte in code.bytes() {
        if byte == b'`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    let fence = "`".repeat(if longest > 0 { longest + 1 } else { 1 });
    let spaces_both =
        code.starts_with(' ') && code.ends_with(' ') && code.bytes().any(|b| b != b' ');
    let pad = if spaces_both || code.starts_with('`') || code.ends_with('`') {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{code}{pad}{fence}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_fence_language_like_the_web_renderer() {
        assert_eq!(extract_fence_language(Some("language-rust hljs")), "rust");
        assert_eq!(extract_fence_language(Some("language-gitignore")), "ini");
        assert_eq!(extract_fence_language(None), "text");
        assert_eq!(extract_fence_language(Some("no-language")), "text");
    }

    #[test]
    fn reads_a_fence_title_or_file_name() {
        assert_eq!(
            extract_fence_title(Some("title=\"src/main.rs\"")),
            Some("src/main.rs".to_owned())
        );
        assert_eq!(
            extract_fence_title(Some("file='a.rs'")),
            Some("a.rs".to_owned())
        );
        assert_eq!(
            extract_fence_title(Some("filename=Makefile")),
            Some("Makefile".to_owned())
        );
        assert_eq!(
            extract_fence_title(Some("src/main.rs highlight=1")),
            Some("src/main.rs".to_owned())
        );
        assert_eq!(extract_fence_title(Some("highlight=1")), None);
        assert_eq!(extract_fence_title(None), None);
    }

    #[test]
    fn builds_the_highlight_cache_key_and_size() {
        let key = create_highlight_cache_key("let x = 1;\n", "rust", "dark");
        assert_eq!(key, "4:rust:dark:let x = 1;\n");
        assert_eq!(
            estimate_highlighted_size(10, key.len()),
            (key.len() + 10) * 2
        );
    }

    #[test]
    fn serializes_code_with_a_longer_fence() {
        assert_eq!(
            serialize_code_block_to_markdown("let x = 1;\n", Some("rust")),
            "```rust\nlet x = 1;\n```\n\n"
        );
        assert_eq!(
            serialize_code_block_to_markdown("`inline`\n", None),
            "````\n`inline`\n````\n\n"
        );
    }

    #[test]
    fn copies_language_blocks_as_markdown_and_plain_blocks_as_source() {
        assert_eq!(
            code_block_copy_payload("let x = 1;\n", Some("rust")),
            "```rust\nlet x = 1;\n```\n\n"
        );
        assert_eq!(code_block_copy_payload("plain\n", None), "plain");
        assert_eq!(code_block_copy_payload("plain\n", Some("")), "plain");
    }

    #[test]
    fn wraps_inline_code_with_a_fence_that_cannot_break() {
        assert_eq!(wrap_inline_code("plain"), "`plain`");
        assert_eq!(wrap_inline_code("a ` b"), "``a ` b``");
        assert_eq!(wrap_inline_code(" padded "), "`  padded  `");
    }
}
