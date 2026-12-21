#![allow(dead_code)]

//! Port of `packages/shared/src/themeCss.ts` (113 lines).
//!
//! Declarations: `FETCHES_BY_STRING`, `URL_NOT_LOCAL`, `ESCAPE`, `STRING`,
//! `URL_OR_STRING`, `CSS_TOKENS`, `withoutStrings`, `fetchesOutsideStrings`,
//! `themeCssValueFetches`, `themeCssLoadsRemoteFiles`, `THEME_CSS_HOOKS`,
//! `THEME_GUIDE`. The regex tokenizer is ported as a hand scanner that reads
//! tokens left to right in the same order the TS regex alternation does.
//! `THEME_GUIDE` joins the merged `theme_palettes::THEME_COLOR_ROLES`.

use std::sync::LazyLock;

use regex::Regex;

use crate::theme_palettes::THEME_COLOR_ROLES;

/// `FETCHES_BY_STRING` (line 3).
pub const FETCHES_BY_STRING_VAL: &str = r"image-set\(|\bsrc\(";

/// `URL_NOT_LOCAL` (line 5). Only CSS whitespace may come first; `\s` also
/// matches U+00A0, which makes the address relative.
pub const URL_NOT_LOCAL_VAL: &str = r#"url\((?![ \t\n\f\r]*["']?(?:data:|#))"#;

/// `ESCAPE` (line 9).
pub const ESCAPE_VAL: &str =
    r"\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])";

/// `STRING` (line 10): "(?:ESCAPE|[^"\\\n\r\f])*"|'(?:ESCAPE|[^'\\\n\r\f])*' with ESCAPE expanded.
pub const STRING_VAL: &str = r#""(?:\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])|[^"\\\n\r\f])*"|'(?:\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])|[^'\\\n\r\f])*'"#;

/// `URL_OR_STRING` (line 11).
pub const URL_OR_STRING_VAL: &str = r#"url\((?![ \t\n\f\r]*["\'])([^)]*)|url\([ \t\n\f\r]*("(?:\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])|[^"\\\n\r\f])*"|'(?:\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])|[^'\\\n\r\f])*')|"(?:\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])|[^"\\\n\r\f])*"|'(?:\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])|[^'\\\n\r\f])*'|\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])"#;

/// `CSS_TOKENS` (line 12).
pub const CSS_TOKENS_VAL: &str = r#"\/\*[\s\S]*?\*\/|url\((?![ \t\n\f\r]*["\'])([^)]*)|url\([ \t\n\f\r]*("(?:\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])|[^"\\\n\r\f])*"|'(?:\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])|[^'\\\n\r\f])*')|"(?:\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])|[^"\\\n\r\f])*"|'(?:\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])|[^'\\\n\r\f])*'|\\(?:(?:[0-9a-fA-F]{6}|[0-9a-fA-F]{1,5}(?![0-9a-fA-F]))(?:\r\n|[\n\r\f])?|\r\n|[^0-9a-fA-F])"#;

static FETCHES_BY_STRING_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(&format!("(?i){FETCHES_BY_STRING_VAL}")).ok());
static IMPORT_RE: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new("(?i)@import").ok());

/// `URL_NOT_LOCAL` (line 5) as a manual scan: the `regex` crate has no
/// lookahead, so find each `url(` and apply the negative lookahead
/// `[ \t\n\f\r]*["']?(?:data:|#)` by hand. Only CSS whitespace may come
/// first; `\s` also matches U+00A0, which makes the address relative
/// (the Unicode `\s` class here is CSS whitespace only, per the comment).
fn url_not_local_matches(code: &str) -> bool {
    let bytes = code.as_bytes();
    let mut index = 0usize;
    while index + 4 <= bytes.len() {
        if starts_url(bytes, index) {
            let mut probe = index + 4;
            while probe < bytes.len() && is_css_ws(bytes[probe]) {
                probe += 1;
            }
            if matches!(bytes.get(probe), Some(b'"' | b'\'')) {
                probe += 1;
            }
            let rest = &code[probe..];
            let local =
                rest.len() >= 5 && rest[..5].eq_ignore_ascii_case("data:") || rest.starts_with('#');
            if !local {
                return true;
            }
        }
        index += 1;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Comment,
    UnquotedUrl,
    QuotedUrl,
    String,
    Escape,
}

#[derive(Debug, Clone, Copy)]
struct Token {
    kind: TokenKind,
    start: usize,
    end: usize,
    /// Capture groups of the TS regex, as byte ranges.
    address: Option<(usize, usize)>,
    url_string: Option<(usize, usize)>,
}

fn is_css_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0c | b'\r')
}

fn is_hex(byte: u8) -> bool {
    byte.is_ascii_hexdigit()
}

/// `ESCAPE` match starting at `start` (which must be `\`). Returns end offset.
fn match_escape(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'\\') {
        return None;
    }
    let mut index = start + 1;
    if index >= bytes.len() {
        return None;
    }
    // Hex form: 1-6 digits with optional following whitespace run.
    if is_hex(bytes[index]) {
        let hex_start = index;
        let mut count = 0usize;
        while index < bytes.len() && is_hex(bytes[index]) && count < 6 {
            index += 1;
            count += 1;
        }
        let digits = index - hex_start;
        if digits == 6 || !(index < bytes.len() && is_hex(bytes[index])) {
            // Optional (?:\r\n|[\n\r\f])?
            if bytes.get(index) == Some(&b'\r') && bytes.get(index + 1) == Some(&b'\n') {
                index += 2;
            } else if matches!(bytes.get(index), Some(b'\n' | b'\r' | 0x0c)) {
                index += 1;
            }
            return Some(index);
        }
        return None;
    }
    // \r\n form.
    if bytes.get(index) == Some(&b'\r') && bytes.get(index + 1) == Some(&b'\n') {
        return Some(index + 2);
    }
    // Single char.
    Some(index + 1)
}

/// `STRING` match starting at `start` (single or double quote).
fn match_string(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = *bytes.get(start)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let mut index = start + 1;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\\' {
            index = match_escape(bytes, index)?;
            continue;
        }
        if byte == quote {
            return Some(index + 1);
        }
        if matches!(byte, b'\n' | b'\r' | 0x0c) {
            return None;
        }
        index += 1;
    }
    None
}

/// Whether `url(` appears at `start` (case-insensitive).
fn starts_url(bytes: &[u8], start: usize) -> bool {
    bytes.len() >= start + 4
        && bytes[start].eq_ignore_ascii_case(&b'u')
        && bytes[start + 1].eq_ignore_ascii_case(&b'r')
        && bytes[start + 2].eq_ignore_ascii_case(&b'l')
        && bytes[start + 3] == b'('
}

/// Next token at or after `from`, mirroring `CSS_TOKENS` alternation order:
/// comment, then `URL_OR_STRING` (unquoted url, quoted url, string, escape).
fn next_token(input: &str, from: usize) -> Option<Token> {
    let bytes = input.as_bytes();
    let mut index = from;
    while index < bytes.len() {
        // Comment: /* ... */ (non-greedy).
        if bytes[index] == b'/'
            && bytes.get(index + 1) == Some(&b'*')
            && let Some(end_offset) = input[index + 2..].find("*/")
        {
            return Some(Token {
                kind: TokenKind::Comment,
                start: index,
                end: index + 2 + end_offset + 2,
                address: None,
                url_string: None,
            });
        }
        // url( ... : unquoted unless whitespace then a quote follows.
        if starts_url(bytes, index) {
            let mut probe = index + 4;
            while probe < bytes.len() && is_css_ws(bytes[probe]) {
                probe += 1;
            }
            let quoted = matches!(bytes.get(probe), Some(b'"' | b'\''));
            if !quoted {
                if let Some(close_offset) = input[index + 4..].find(')') {
                    let close = index + 4 + close_offset;
                    return Some(Token {
                        kind: TokenKind::UnquotedUrl,
                        start: index,
                        end: close + 1,
                        address: Some((index + 4, close)),
                        url_string: None,
                    });
                }
            } else if let Some(string_end) = match_string(bytes, probe) {
                // The regex's quoted-url branch matches url( ws* STRING; the
                // closing paren is NOT consumed by the token.
                return Some(Token {
                    kind: TokenKind::QuotedUrl,
                    start: index,
                    end: string_end,
                    address: None,
                    url_string: Some((probe, string_end)),
                });
            }
            // Fall through: the string itself is matched next iteration.
        }
        // String.
        if matches!(bytes[index], b'"' | b'\'')
            && let Some(end) = match_string(bytes, index)
        {
            return Some(Token {
                kind: TokenKind::String,
                start: index,
                end,
                address: None,
                url_string: None,
            });
        }
        // Escape.
        if bytes[index] == b'\\'
            && let Some(end) = match_escape(bytes, index)
        {
            return Some(Token {
                kind: TokenKind::Escape,
                start: index,
                end,
                address: None,
                url_string: None,
            });
        }
        index += 1;
    }
    None
}

fn is_data_or_fragment(address: &str) -> bool {
    let mut index = 0usize;
    let bytes = address.as_bytes();
    while index < bytes.len() && is_css_ws(bytes[index]) {
        index += 1;
    }
    if matches!(bytes.get(index), Some(b'"' | b'\'')) {
        index += 1;
    }
    let rest = &address[index..];
    rest.len() >= 5 && rest[..5].eq_ignore_ascii_case("data:") || rest.starts_with('#')
}

/// The code with its strings and comments removed, keeping `url(` where a quoted url() can load a
/// file. A declaration value keeps a comment or quoted url() that holds an escape. In a stylesheet
/// an unquoted url() is judged by its address too. (`withoutStrings`)
fn without_strings(code: &str, stylesheet: bool) -> String {
    let mut result = String::with_capacity(code.len());
    let mut cursor = 0usize;
    while let Some(token) = next_token(code, cursor) {
        result.push_str(&code[cursor..token.start]);
        let token_text = &code[token.start..token.end];
        let url_range = if stylesheet {
            token.address.or(token.url_string)
        } else {
            token.url_string
        };
        if let Some((value_start, value_end)) = url_range {
            let url = &code[value_start..value_end];
            if !stylesheet && url.contains('\\') {
                result.push_str(token_text);
            } else if is_data_or_fragment(url) {
                // "" (skipped)
            } else {
                result.push_str("url(");
            }
        } else if token.kind == TokenKind::Comment {
            if stylesheet {
                // ""
            } else if token_text.contains('\\') {
                result.push_str(token_text);
            } else {
                result.push(' ');
            }
        } else if token_text.starts_with(['"', '\'']) {
            // "" (string removed)
        } else {
            result.push_str(token_text);
        }
        cursor = token.end;
    }
    result.push_str(&code[cursor..]);
    result
}

fn fetches_outside_strings(code: &str) -> bool {
    let by_string = FETCHES_BY_STRING_RE
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(code));
    let not_local = url_not_local_matches(code);
    by_string || not_local
}

/// Whether one declaration value can load a remote file. Clients drop those declarations.
/// Values with var() can keep escapes that spell `var` or `url`. Refuse escapes that survive
/// removing plain strings, including escapes in URL addresses.
pub fn theme_css_value_fetches(value: &str) -> bool {
    let code = without_strings(value, false);
    code.contains('\\') || fetches_outside_strings(&code)
}

/// A text check for early feedback. CSS escapes can dodge it; the client check is the guard.
pub fn theme_css_loads_remote_files(css: &str) -> bool {
    let code = without_strings(css, true);
    let imports = IMPORT_RE
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(&code));
    imports || fetches_outside_strings(&code)
}

/// `THEME_CSS_HOOKS` (lines 58–91): selectors theme CSS may rely on. Other class
/// names are Tailwind utilities and change between releases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeCssHook {
    pub selector: &'static str,
    pub styles: &'static str,
}

pub const THEME_CSS_HOOKS: &[ThemeCssHook] = &[
    ThemeCssHook {
        selector: r#"[data-slot="sidebar"]"#,
        styles: "app sidebar",
    },
    ThemeCssHook {
        selector: r#"[data-slot="sidebar-inner"]"#,
        styles: "sidebar surface",
    },
    ThemeCssHook {
        selector: "[data-thread-item]",
        styles: "sidebar thread row",
    },
    ThemeCssHook {
        selector: r#"[data-slot="project-monogram"]"#,
        styles: "project icon with letters; its svg holds the tile",
    },
    ThemeCssHook {
        selector: "[data-chat-header]",
        styles: "chat header",
    },
    ThemeCssHook {
        selector: r#"[data-workspace-area="conversation"]"#,
        styles: "chat area, behind the messages",
    },
    ThemeCssHook {
        selector: ".messages-timeline-scroll",
        styles: "chat scroller",
    },
    ThemeCssHook {
        selector: "[data-timeline-row-kind]",
        styles: "chat row, such as =\"message\" or =\"work\"",
    },
    ThemeCssHook {
        selector: r#"[data-message-role="user"]"#,
        styles: "user message row",
    },
    ThemeCssHook {
        selector: "[data-user-message-bubble]",
        styles: "user message bubble",
    },
    ThemeCssHook {
        selector: r#"[data-message-role="assistant"]"#,
        styles: "assistant message row",
    },
    ThemeCssHook {
        selector: ".chat-markdown",
        styles: "assistant text",
    },
    ThemeCssHook {
        selector: ".chat-markdown-codeblock",
        styles: "code block",
    },
    ThemeCssHook {
        selector: "[data-chat-composer-form]",
        styles: "composer",
    },
    ThemeCssHook {
        selector: r#"[data-slot="composer-host"]"#,
        styles: "composer card",
    },
    ThemeCssHook {
        selector: ".composer-tiptap",
        styles: "composer text",
    },
    ThemeCssHook {
        selector: "[data-thread-details-card]",
        styles: "thread details card",
    },
    ThemeCssHook {
        selector: "[data-thread-terminal-drawer]",
        styles: "terminal drawer",
    },
    ThemeCssHook {
        selector: "[data-settings-page-scroll]",
        styles: "settings page",
    },
    ThemeCssHook {
        selector: r#"[data-slot="button"]"#,
        styles: "button",
    },
    ThemeCssHook {
        selector: r#"[data-slot="input"]"#,
        styles: "text input",
    },
    ThemeCssHook {
        selector: r#"[data-slot="switch"]"#,
        styles: "switch",
    },
    ThemeCssHook {
        selector: r#"[data-slot="select-trigger"]"#,
        styles: "select",
    },
    ThemeCssHook {
        selector: r#"[data-slot="dialog-popup"]"#,
        styles: "dialog",
    },
    ThemeCssHook {
        selector: r#"[data-slot="popover-popup"]"#,
        styles: "popover",
    },
    ThemeCssHook {
        selector: r#"[data-slot="menu-popup"]"#,
        styles: "menu",
    },
    ThemeCssHook {
        selector: r#"[data-slot="tooltip-popup"]"#,
        styles: "tooltip",
    },
    ThemeCssHook {
        selector: r#"[data-slot="scroll-area-scrollbar"]"#,
        styles: "overlay scrollbar",
    },
    ThemeCssHook {
        selector: r#"[data-slot="scroll-area-thumb"]"#,
        styles: "overlay scrollbar thumb",
    },
];

/// `THEME_GUIDE` (lines 94–113): what an agent needs to restyle the app.
/// `t3_theme_read` returns it.
pub fn theme_guide() -> String {
    let mut lines: Vec<String> = vec![
        "Themes restyle Ortres on web and desktop. Mobile does not use them.".to_string(),
        String::new(),
        "Colors: `canvas` and `accent` (hex) derive a full palette. `colors` overrides single roles, and `variants.light` or `variants.dark` does that for the other appearance. Prefer colors over CSS.".to_string(),
        format!("Roles: {}.", THEME_COLOR_ROLES.join(", ")),
        String::new(),
        "CSS: `css` applies after the app's styles. Use `.dark` or `:root:not(.dark)` for one appearance.".to_string(),
        "It cannot load files: no @import, no image-set(), and url() only with data: or #id.".to_string(),
        "For a background image, copy a JPEG, PNG, or WebP file of up to 16 MB to `<themesDir>/<themeId>.jpg` (or .png, .webp), beside the theme file. CSS shows it with `var(--theme-background-image)`, such as `[data-workspace-area=\"conversation\"] { background: var(--theme-background-image) center / cover no-repeat; }`. Delete the file to remove it. Do not embed images in `css`: it holds 100,000 characters.".to_string(),
        "The app's own rules can be more specific. If a rule has no effect, add !important.".to_string(),
        "It cannot reach the terminal text, the file tree, or diff internals. Use color roles for those.".to_string(),
        "Native scrollbars take `::-webkit-scrollbar` and `::-webkit-scrollbar-thumb`.".to_string(),
        "Icons are `svg.lucide`. stroke-width, stroke-linecap, and stroke-linejoin restyle them.".to_string(),
        String::new(),
        "Stable selectors (other class names change between releases, so do not use them):".to_string(),
    ];
    for hook in THEME_CSS_HOOKS {
        lines.push(format!("- {}: {}", hook.selector, hook.styles));
    }
    lines.push(String::new());
    lines.push(
        "You cannot see the result. Make small changes, then ask the user how it looks."
            .to_string(),
    );
    lines.push("To undo, set `t3-code`, the stock Ortres theme, or another built-in theme. An empty `current` means the stock theme or no environment theme.".to_string());
    lines.join("\n")
}

/// `THEME_GUIDE` (line 94): the joined guide, computed once.
pub static THEME_GUIDE: LazyLock<String> = LazyLock::new(theme_guide);

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    // %23 decodes to # inside the SVG, so url(%23g) names its own gradient.
    const SVG_WITH_OWN_GRADIENT: &str = "data:image/svg+xml,%3Csvg xmlns=%22http://www.w3.org/2000/svg%22%3E%3ClinearGradient id=%22g%22/%3E%3Crect fill=%22url(%23g)%22/%3E%3C/svg%3E";

    // TS: themeCssValueFetches it.each (17 cases, property irrelevant to result)
    #[test]
    fn theme_css_value_fetches_cases() {
        let cases: Vec<(&str, bool)> = vec![
            ("url(\"https://example.com/a\")", true),
            ("url(\"/api/thing\")", true),
            ("image-set(\"https://example.com/a\" 1x)", true),
            ("u\\72l(https://example.com/a)", true),
            ("im\\61ge-set(var(--leak) 1x)", true),
            ("v\\61r(--none, u\\72l(https://example.com/a))", true),
            ("url(\"\u{a0}data:/../../probe\")", true),
            ("url(\"data:image/png;base64,AA\")", false),
            (
                "url(\"data:image/svg+xml,%3Csvg xmlns=%22http://www.w3.org/2000/svg%22%3E%3ClinearGradient id=%22g%22/%3E%3Crect fill=%22url(%23g)%22/%3E%3C/svg%3E\")",
                false,
            ),
            ("\"url('data:\" url(\"https://evil.example/a\") \"'\"", true),
            ("/* \" */ url(https://evil.example/a) /* \" */", true),
            (r#""Theme preview: \"ready\"""#, false),
            (r#"'It\'s ready'"#, false),
            ("url(\"#icon\") / \"The \"ready\" icon\"", false),
            ("url(\"#blur\")", false),
            ("var(--pattern)", false),
            ("red", false),
        ];
        assert_eq!(cases.len(), 17);
        for (index, (value, fetches)) in cases.iter().enumerate() {
            assert_eq!(
                theme_css_value_fetches(value),
                *fetches,
                "case {index}: {value:?}"
            );
        }
    }

    // TS: themeCssLoadsRemoteFiles it.each (11 cases)
    #[test]
    fn theme_css_loads_remote_files_cases() {
        let cases: Vec<(&str, bool)> = vec![
            ("[data-chat-header]::after { content: \"@import\"; }", false),
            (".a::after { content: \"say \\\"@import\\\"\"; }", false),
            (".a::after { content: \"a\\\r\n@import\"; }", false),
            (".a::after { content: \"\\22\r\n@import\"; }", false),
            (
                ".a::after { content: \"/*\"; } /* note */ .b::after { content: \"@import\"; }",
                false,
            ),
            (
                "/* @import \"x.css\"; */ .a::after { content: \"*/\"; }",
                false,
            ),
            (
                ".a { background-image: url(data:image/svg+xml,%3Csvg%20xmlns=%22http://www.w3.org/2000/svg%22%3E%3C!--/*@import*/--%3E%3C/svg%3E); }",
                false,
            ),
            ("@import \"x.css\";", true),
            (".a\\\" {} @import \"x.css\"; .b\\\" {}", true),
            (".a::after { content: \"\\\\\"; } @import \"x.css\";", true),
            (
                ".a { background: url(https://example.invalid/x.png); }",
                true,
            ),
        ];
        assert_eq!(cases.len(), 11);
        for (index, (css, loads)) in cases.iter().enumerate() {
            assert_eq!(
                theme_css_loads_remote_files(css),
                *loads,
                "case {index}: {css:?}"
            );
        }
    }

    // TS: themeCssLoadsRemoteFiles it "allows a url() inside a data: address"
    #[test]
    fn loads_remote_files_allows_url_inside_data_address() {
        let css = format!(".repro {{ background-image: url('{SVG_WITH_OWN_GRADIENT}'); }}");
        assert!(!theme_css_loads_remote_files(&css));
    }

    // TS: THEME_CSS_HOOKS / THEME_GUIDE shape (guide is asserted by
    // themeCss.test.ts in apps/web upstream; here we pin counts and join).
    #[test]
    fn hooks_and_guide_shape() {
        assert_eq!(THEME_CSS_HOOKS.len(), 29);
        assert_eq!(THEME_CSS_HOOKS[0].selector, r#"[data-slot="sidebar"]"#);
        assert_eq!(
            THEME_CSS_HOOKS.last().expect("last hook").styles,
            "overlay scrollbar thumb"
        );
        let guide = THEME_GUIDE.as_str();
        assert!(guide.starts_with("Themes restyle Ortres on web and desktop."));
        assert!(guide.contains(&format!("Roles: {}.", THEME_COLOR_ROLES.join(", "))));
        assert!(guide.contains("- [data-slot=\"sidebar\"]: app sidebar"));
        assert!(
            guide.ends_with("An empty `current` means the stock theme or no environment theme.")
        );
        assert_eq!(theme_guide(), guide);
    }
}
