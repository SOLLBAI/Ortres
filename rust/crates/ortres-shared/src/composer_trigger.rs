//! `@`-mention detection and the Markdown links mentions become, from
//! `packages/shared/src/composerTrigger.ts`. The `/`, `$` and `#` triggers are not ported.
//! Offsets are UTF-8 byte offsets.

use crate::codex_file_citations::{parse_markdown_file_link, starts_with_scheme_or_root};

/// The `path` kind of `ComposerTrigger`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathTrigger {
    pub query: String,
    /// `rangeStart`
    pub range_start: usize,
    /// `rangeEnd`
    pub range_end: usize,
}

/// `composerFileLinkBasename`
pub fn composer_file_link_basename(path: &str) -> &str {
    path.rfind(['/', '\\'])
        .map_or(path, |index| &path[index + 1..])
}

fn escape_markdown_link_label(label: &str) -> String {
    let mut escaped = String::with_capacity(label.len());
    for ch in label.chars() {
        if matches!(ch, '\\' | '[' | ']' | '*' | '_' | '&') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// `encodeURI`, then `( ) & # ? \`, which `encodeURI` keeps or a Markdown parser would read.
pub(crate) fn encode_markdown_link_destination(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b";,/:@=+$-_.!~*'".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

/// A relative destination the parser rejects (`C%23/Program.cs`) gets `./`.
pub(crate) fn needs_dot_slash_prefix(path: &str) -> bool {
    !path.is_empty()
        && !parse_markdown_file_link(&encode_markdown_link_destination(path))
        && !starts_with_scheme_or_root(path)
}

/// `serializeComposerFileLink`
pub fn serialize_composer_file_link(path: &str) -> String {
    let label = escape_markdown_link_label(composer_file_link_basename(path));
    let destination = encode_markdown_link_destination(path);
    let prefix = if needs_dot_slash_prefix(path) {
        "./"
    } else {
        ""
    };
    format!("[{label}]({prefix}{destination})")
}

/// `detectComposerTrigger`, for a word that starts with `@`.
pub fn detect_path_trigger(text: &str, cursor: usize) -> Option<PathTrigger> {
    let before = text.get(..cursor)?;
    let range_start = before
        .rfind([' ', '\n', '\t', '\r'])
        .map_or(0, |index| index + 1);
    let query = before[range_start..].strip_prefix('@')?;
    Some(PathTrigger {
        query: query.to_owned(),
        range_start,
        range_end: cursor,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn serializes_paths_as_links_a_markdown_parser_reads_back() {
        for (path, link) in [
            ("src/index.ts", "[index.ts](src/index.ts)"),
            (
                "docs/My File (draft).md",
                "[My File (draft).md](docs/My%20File%20%28draft%29.md)",
            ),
            (
                "C:\\repo\\src\\index.ts",
                "[index.ts](C:%5Crepo%5Csrc%5Cindex.ts)",
            ),
            ("@scope/package.json", "[package.json](@scope/package.json)"),
            ("C#/Program.cs", "[Program.cs](./C%23/Program.cs)"),
            ("pkg/__init__.py", "[\\_\\_init\\_\\_.py](pkg/__init__.py)"),
            (
                "ghi chú/việc.md",
                "[việc.md](ghi%20ch%C3%BA/vi%E1%BB%87c.md)",
            ),
        ] {
            assert_eq!(serialize_composer_file_link(path), link);
        }
    }

    #[test]
    fn finds_the_mention_the_cursor_is_in() {
        let trigger = |text: &str| detect_path_trigger(text, text.len());
        assert_eq!(
            trigger("Please check @src/com"),
            Some(PathTrigger {
                query: "src/com".to_owned(),
                range_start: 13,
                range_end: 21
            })
        );
        assert_eq!(trigger("xem\n@").unwrap().query, "");
        assert_eq!(trigger("mail a@b.c"), None);
        assert_eq!(trigger("@src done"), None);
        assert_eq!(detect_path_trigger("@src done", 3).unwrap().query, "sr");
    }
}
