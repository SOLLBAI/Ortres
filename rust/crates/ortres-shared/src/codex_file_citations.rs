#![allow(dead_code)]
//! Port of `packages/shared/src/codexFileCitations.ts`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use ortres_paths::{is_windows_absolute_path, strip_slash_prefixed_windows_drive};
use regex::Regex;

/// `CodexFileCitationLink`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexFileCitationLink {
    pub path: String,
    pub href: String,
    pub label: String,
    pub line_range_start: Option<i64>,
}

/// `CodexFileCitationAttributes`: `Readonly<Record<string, string | null | undefined>>`.
pub type CodexFileCitationAttributes = BTreeMap<String, Option<String>>;

fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// `positiveInteger`: JS `Number(value)` that is a safe integer greater than zero.
fn positive_integer(value: Option<&str>) -> Option<i64> {
    let value = value?;
    if js_trim(value).is_empty() {
        return None;
    }
    let parsed = js_number(value)?;
    if parsed.is_finite() && parsed.fract() == 0.0 && parsed > 0.0 {
        if parsed > MAX_SAFE_INTEGER as f64 {
            return None;
        }
        let integer = parsed as i64;
        if integer > 0 && integer <= MAX_SAFE_INTEGER {
            return Some(integer);
        }
    }
    None
}

/// JS `Number(text)`.
fn js_number(text: &str) -> Option<f64> {
    let trimmed = js_trim(text);
    if trimmed.is_empty() {
        return Some(0.0);
    }
    let lower = trimmed.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16u32), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lower.strip_prefix(prefix) {
            return u64::from_str_radix(digits, radix)
                .ok()
                .map(|value| value as f64);
        }
    }
    if lower == "infinity" || lower == "+infinity" {
        return Some(f64::INFINITY);
    }
    if lower == "-infinity" {
        return Some(f64::NEG_INFINITY);
    }
    trimmed.parse::<f64>().ok()
}

/// `citationLabel`.
fn citation_label(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let normalized = normalized.trim_end_matches('/');
    let label = match normalized.rfind('/') {
        Some(index) => &normalized[index + 1..],
        None => normalized,
    };
    if !label.is_empty() {
        return label.to_string();
    }
    if !normalized.is_empty() {
        return normalized.to_string();
    }
    "File".to_string()
}

pub(crate) fn has_relative_prefix(path: &str) -> bool {
    path.starts_with("~/") || path.starts_with("./") || path.starts_with("../")
}

fn matches_cached(cell: &'static OnceLock<Option<Regex>>, pattern: &str, text: &str) -> bool {
    cell.get_or_init(|| Regex::new(pattern).ok())
        .as_ref()
        .is_some_and(|regex| regex.is_match(text))
}

static RELATIVE_FILE_PATH_RE: OnceLock<Option<Regex>> = OnceLock::new();
static RELATIVE_FILE_NAME_RE: OnceLock<Option<Regex>> = OnceLock::new();
static ELIDED_PATH_SEGMENT_RE: OnceLock<Option<Regex>> = OnceLock::new();
static FILE_EXTENSION_RE: OnceLock<Option<Regex>> = OnceLock::new();

const RELATIVE_FILE_PATH_PATTERN: &str = r"^(?:[\p{L}\p{M}\p{N}._$+@()\[\]-]+(?: +[\p{L}\p{M}\p{N}._$+@()\[\]-]+)*/)+(?:[\p{L}\p{M}\p{N}._$+@()\[\]-]+(?: +[\p{L}\p{M}\p{N}._$+@()\[\]-]+)*(?::[0-9]+(?::[0-9]+|-[0-9]+)?)?)?$";
const RELATIVE_FILE_NAME_PATTERN: &str = r"^[\p{L}\p{M}\p{N}._$+()\[\]-]+(?: +[\p{L}\p{M}\p{N}._$+()\[\]-]+)*\.[\p{L}\p{M}\p{N}_-]+(?::[0-9]+(?::[0-9]+|-[0-9]+)?)?$";
const ELIDED_PATH_SEGMENT_PATTERN: &str = r"(?:^|[\\/])(?:\.{3,}|\u{2026})(?:[\\/]|$)";
const FILE_EXTENSION_PATTERN: &str = r"\.[A-Za-z0-9_-]+$";

const EXTENSIONLESS_FILE_NAMES: [&str; 27] = [
    "Makefile",
    "makefile",
    "GNUmakefile",
    "Dockerfile",
    "Containerfile",
    "Justfile",
    "justfile",
    "Rakefile",
    "Gemfile",
    "Procfile",
    "Brewfile",
    "Caddyfile",
    "Vagrantfile",
    "Jenkinsfile",
    "Podfile",
    "Fastfile",
    "BUILD",
    "WORKSPACE",
    "LICENSE",
    "LICENCE",
    "COPYING",
    "NOTICE",
    "AUTHORS",
    "CONTRIBUTORS",
    "CHANGELOG",
    "README",
    "CODEOWNERS",
];

pub(crate) const POSIX_FILE_ROOT_PREFIXES: [&str; 24] = [
    "/Users/",
    "/home/",
    "/tmp/",
    "/var/",
    "/etc/",
    "/opt/",
    "/mnt/",
    "/Volumes/",
    "/private/",
    "/root/",
    "/usr/",
    "/bin/",
    "/sbin/",
    "/lib/",
    "/lib64/",
    "/srv/",
    "/dev/",
    "/proc/",
    "/sys/",
    "/run/",
    "/boot/",
    "/media/",
    "/workspace/",
    "/workspaces/",
];

pub(crate) fn is_extensionless_file_name(name: &str) -> bool {
    EXTENSIONLESS_FILE_NAMES.contains(&name)
}

pub(crate) fn has_position_suffix(path: &str) -> bool {
    // /:[0-9]+(?::[0-9]+|-[0-9]+)?$/
    let bytes = path.as_bytes();
    let Some(colon) = path.rfind(':') else {
        return false;
    };
    let rest = &path[colon + 1..];
    parse_position_tail(rest) && bytes.get(colon) == Some(&b':')
}

/// Matches `\d+(?::\d+|-\d+)?`.
fn parse_position_tail(rest: &str) -> bool {
    let bytes = rest.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == 0 {
        return false;
    }
    if index == bytes.len() {
        return true;
    }
    if bytes[index] == b'-' {
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        return index > start && index == bytes.len();
    }
    if bytes[index] == b':' {
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        return index > start && index == bytes.len();
    }
    false
}

pub(crate) fn strip_position_suffix(path: &str) -> &str {
    if has_position_suffix(path) {
        match path.rfind(':') {
            Some(index) => &path[..index],
            None => path,
        }
    } else {
        path
    }
}

fn is_elided_path_segment(path: &str) -> bool {
    matches_cached(&ELIDED_PATH_SEGMENT_RE, ELIDED_PATH_SEGMENT_PATTERN, path)
}

pub(crate) fn has_file_extension(path: &str) -> bool {
    matches_cached(&FILE_EXTENSION_RE, FILE_EXTENSION_PATTERN, path)
}

fn looks_like_posix_filesystem_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    if POSIX_FILE_ROOT_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix))
    {
        return true;
    }
    if has_position_suffix(path) {
        return true;
    }
    let basename = match path.rfind('/') {
        Some(index) => &path[index + 1..],
        None => path,
    };
    is_extensionless_file_name(basename) || has_file_extension(basename)
}

fn looks_like_file_path(path: &str, authored_path: &str) -> bool {
    if is_windows_absolute_path(path) || has_relative_prefix(path) {
        return true;
    }
    if path.starts_with('/') {
        return looks_like_posix_filesystem_path(authored_path);
    }
    if is_extensionless_file_name(path) {
        return true;
    }
    matches_cached(
        &RELATIVE_FILE_PATH_RE,
        RELATIVE_FILE_PATH_PATTERN,
        authored_path,
    ) || matches_cached(&RELATIVE_FILE_NAME_RE, RELATIVE_FILE_NAME_PATTERN, path)
}

fn has_external_scheme(path: &str) -> bool {
    if is_windows_absolute_path(path) {
        return false;
    }
    let bytes = path.as_bytes();
    let Some(first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let mut index = 1usize;
    while index < bytes.len()
        && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'+' | b'.' | b'-'))
    {
        index += 1;
    }
    if bytes.get(index) != Some(&b':') {
        return false;
    }
    let rest = &path[index + 1..];
    if rest.starts_with("//") {
        return true;
    }
    !parse_position_tail(rest)
}

// ---- The recognition side of `markdownLinks.ts` `parseMarkdownFileLink`. ----
// `markdownLinks.ts` is listed as already available in `ortres-client/markdown_images.rs`, but that
// file only ports `safeDecodeUriComponent`, `normalizeMarkdownLinkDestination`,
// `splitMarkdownLinkSearchAndHash`, `parseFileUrlHref` and image classification; the file-link
// recognition is ported locally here so `ortres-shared` does not depend on `ortres-client`.

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_uri_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub(crate) fn safe_decode_uri_component(value: &str) -> String {
    decode_uri_component(value).unwrap_or_else(|| value.to_string())
}

fn normalize_markdown_link_destination(value: &str) -> &str {
    let trimmed = js_trim(value);
    if trimmed.len() >= 2 && trimmed.starts_with('<') && trimmed.ends_with('>') {
        return &trimmed[1..trimmed.len() - 1];
    }
    trimmed
}

fn split_markdown_link_search_and_hash(value: &str) -> (&str, &str) {
    let (path_with_search, hash) = match value.find('#') {
        Some(index) => (&value[..index], &value[index..]),
        None => (value, ""),
    };
    let path = match path_with_search.find('?') {
        Some(index) => &path_with_search[..index],
        None => path_with_search,
    };
    (path, hash)
}

fn parse_file_url_href(href: &str) -> Option<(String, String)> {
    let trimmed = js_trim(href);
    if !trimmed.to_ascii_lowercase().starts_with("file:") {
        return None;
    }
    let rest = &trimmed[5..];
    let (path_part, hash) = match rest.find('#') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if let Some(after_slashes) = path_part.strip_prefix("//") {
        let (authority, pathname) = match after_slashes.find('/') {
            Some(index) => (&after_slashes[..index], &after_slashes[index..]),
            None => (after_slashes, ""),
        };
        let host = safe_decode_uri_component(authority);
        if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
            if pathname.is_empty() {
                return None;
            }
            return Some((pathname.to_string(), hash.to_string()));
        }
        if pathname.is_empty() {
            return None;
        }
        return Some((
            format!("\\\\{host}{}", pathname.replace('/', "\\")),
            hash.to_string(),
        ));
    }
    if path_part.is_empty() {
        return None;
    }
    Some((path_part.to_string(), hash.to_string()))
}

pub(crate) fn parse_markdown_file_link(href: &str) -> bool {
    markdown_file_link_parts(href).is_some()
}

/// The decoded path of a link that names a file, a `:line` suffix included, and its `#` part.
pub(crate) fn markdown_file_link_parts(href: &str) -> Option<(String, String)> {
    let normalized = normalize_markdown_link_destination(href);
    if normalized.is_empty() || normalized.starts_with('#') || normalized.starts_with("//") {
        return None;
    }
    let source = if normalized.to_ascii_lowercase().starts_with("file:") {
        parse_file_url_href(normalized)?
    } else {
        let (path, hash) = split_markdown_link_search_and_hash(normalized);
        (path.to_string(), hash.to_string())
    };
    let decoded_path = safe_decode_uri_component(js_trim(&source.0));
    let path = strip_slash_prefixed_windows_drive(&decoded_path).to_string();
    if path.is_empty() || has_external_scheme(&path) {
        return None;
    }
    let names_a_file = |path: &str| {
        let position_path = strip_position_suffix(path);
        !is_elided_path_segment(position_path) && looks_like_file_path(position_path, path)
    };
    let hash = safe_decode_uri_component(js_trim(&source.1));
    if names_a_file(&path) {
        return Some((path, hash));
    }
    if path.starts_with(['/', '\\']) || is_windows_absolute_path(&path) || !path.contains('\\') {
        return None;
    }
    let path = path.replace('\\', "/");
    names_a_file(&path).then_some((path, hash))
}

pub(crate) fn starts_with_scheme_or_root(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with('\\') {
        return true;
    }
    let bytes = path.as_bytes();
    let Some(first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let mut index = 1usize;
    while index < bytes.len()
        && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'+' | b'.' | b'-'))
    {
        index += 1;
    }
    bytes.get(index) == Some(&b':')
}

fn markdown_destination_path(path: &str) -> String {
    let destination = path
        .replace('%', "%25")
        .replace('#', "%23")
        .replace('?', "%3F");
    // Only disambiguate rejected relative paths; recognized links keep workspace lookup behavior.
    if parse_markdown_file_link(&destination) || starts_with_scheme_or_root(path) {
        destination
    } else {
        format!("./{destination}")
    }
}

/// `resolveCodexFileCitationLink`.
pub fn resolve_codex_file_citation_link(
    attributes: Option<&CodexFileCitationAttributes>,
) -> Option<CodexFileCitationLink> {
    let path = attributes?
        .get("path")?
        .as_deref()
        .map(js_trim)
        .filter(|path| !path.is_empty())?
        .to_string();
    let line_range_start = positive_integer(
        attributes
            .and_then(|attributes| attributes.get("line_range_start"))
            .and_then(|value| value.as_deref()),
    );
    let destination_path = markdown_destination_path(&path);
    let href = match line_range_start {
        Some(line) => format!("{destination_path}#L{line}"),
        None => destination_path,
    };
    Some(CodexFileCitationLink {
        label: citation_label(&path),
        path,
        href,
        line_range_start,
    })
}

/// `markdownLabel`: escapes characters that are Markdown syntax.
fn markdown_label(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '[' | ']' | '*' | '_' | '`' | '<' | '&') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// `markdownDestination`.
fn markdown_destination(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => encoded.push_str("%5C"),
            '&' => encoded.push_str("%26"),
            '<' => encoded.push_str("%3C"),
            '>' => encoded.push_str("%3E"),
            '\r' => encoded.push_str("%0D"),
            '\n' => encoded.push_str("%0A"),
            ch => encoded.push(ch),
        }
    }
    encoded
}

/// `codexFileCitationMarkdown`.
pub fn codex_file_citation_markdown(citation: &CodexFileCitationLink) -> String {
    format!(
        "[{}](<{}>)",
        markdown_label(&citation.label),
        markdown_destination(&citation.href)
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn attributes(pairs: &[(&str, Option<&str>)]) -> CodexFileCitationAttributes {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.map(str::to_string)))
            .collect()
    }

    #[test]
    fn resolve_codex_file_citation_link_resolves_the_attributes_emitted_by_codex() {
        assert_eq!(
            resolve_codex_file_citation_link(Some(&attributes(&[
                (
                    "path",
                    Some("/workspace/outputs/issue-2387-sparse-diagonal.xlsx")
                ),
                ("purpose", Some("output")),
            ]))),
            Some(CodexFileCitationLink {
                path: "/workspace/outputs/issue-2387-sparse-diagonal.xlsx".to_string(),
                href: "/workspace/outputs/issue-2387-sparse-diagonal.xlsx".to_string(),
                label: "issue-2387-sparse-diagonal.xlsx".to_string(),
                line_range_start: None,
            })
        );
    }

    #[test]
    fn resolve_codex_file_citation_link_carries_the_first_cited_line_into_the_file_href() {
        assert_eq!(
            resolve_codex_file_citation_link(Some(&attributes(&[
                ("path", Some("src/main.ts")),
                ("line_range_start", Some("42")),
                ("line_range_end", Some("48")),
                ("git_url", Some("https://example.com/main.ts")),
            ]))),
            Some(CodexFileCitationLink {
                path: "src/main.ts".to_string(),
                href: "src/main.ts#L42".to_string(),
                label: "main.ts".to_string(),
                line_range_start: Some(42),
            })
        );
    }

    #[test]
    fn resolve_codex_file_citation_link_rejects_missing_paths_and_invalid_line_numbers() {
        assert_eq!(
            resolve_codex_file_citation_link(Some(&attributes(&[("purpose", Some("output"))]))),
            None
        );
        assert_eq!(
            resolve_codex_file_citation_link(Some(&attributes(&[
                ("path", Some("src/main.ts")),
                ("line_range_start", Some("not-a-line")),
            ]))),
            Some(CodexFileCitationLink {
                path: "src/main.ts".to_string(),
                href: "src/main.ts".to_string(),
                label: "main.ts".to_string(),
                line_range_start: None,
            })
        );
    }

    #[test]
    fn resolve_codex_file_citation_link_preserves_url_syntax_characters_in_file_paths() {
        assert_eq!(
            resolve_codex_file_citation_link(Some(&attributes(&[
                ("path", Some("reports/100% #1? draft.md")),
                ("line_range_start", Some("7")),
            ]))),
            Some(CodexFileCitationLink {
                path: "reports/100% #1? draft.md".to_string(),
                href: "./reports/100%25 %231%3F draft.md#L7".to_string(),
                label: "100% #1? draft.md".to_string(),
                line_range_start: Some(7),
            })
        );
    }

    #[test]
    fn codex_file_citation_markdown_escapes_markdown_syntax_in_the_visible_filename() {
        let citation = resolve_codex_file_citation_link(Some(&attributes(&[(
            "path",
            Some("reports/*draft*_[copy]`<&.txt"),
        )])))
        .unwrap();
        assert_eq!(
            codex_file_citation_markdown(&citation),
            "[\\*draft\\*\\_\\[copy\\]\\`\\<\\&.txt](<./reports/*draft*_[copy]`%3C%26.txt>)"
        );
    }

    // ---- branch tests ----

    #[test]
    fn resolve_codex_file_citation_link_requires_attributes_and_a_non_blank_path() {
        assert_eq!(resolve_codex_file_citation_link(None), None);
        assert_eq!(
            resolve_codex_file_citation_link(Some(&attributes(&[]))),
            None
        );
        assert_eq!(
            resolve_codex_file_citation_link(Some(&attributes(&[("path", None)]))),
            None
        );
        assert_eq!(
            resolve_codex_file_citation_link(Some(&attributes(&[("path", Some("  \t "))]))),
            None
        );
    }

    #[test]
    fn positive_integer_accepts_safe_positive_integers_only() {
        assert_eq!(positive_integer(Some("42")), Some(42));
        assert_eq!(positive_integer(Some(" 42 ")), Some(42));
        assert_eq!(positive_integer(Some("42.0")), Some(42));
        assert_eq!(positive_integer(Some("1e3")), Some(1_000));
        assert_eq!(positive_integer(Some("0x10")), Some(16));
        assert_eq!(positive_integer(Some("0b101")), Some(5));
        assert_eq!(positive_integer(Some("0")), None);
        assert_eq!(positive_integer(Some("-1")), None);
        assert_eq!(positive_integer(Some("1.5")), None);
        assert_eq!(positive_integer(Some("9007199254740992")), None);
        assert_eq!(
            positive_integer(Some("9007199254740991")),
            Some(9_007_199_254_740_991)
        );
        assert_eq!(positive_integer(Some("not-a-line")), None);
        assert_eq!(positive_integer(Some("")), None);
        assert_eq!(positive_integer(Some("   ")), None);
        assert_eq!(positive_integer(Some("Infinity")), None);
        assert_eq!(positive_integer(None), None);
    }

    #[test]
    fn citation_label_uses_the_last_path_segment_even_after_trailing_separators() {
        assert_eq!(citation_label("src/main.ts"), "main.ts");
        assert_eq!(citation_label("src\\main.ts"), "main.ts");
        assert_eq!(citation_label("src/dir///"), "dir");
        assert_eq!(citation_label("src//"), "src");
        assert_eq!(citation_label("/workspace/outputs/a.xlsx"), "a.xlsx");
        assert_eq!(citation_label("main.ts"), "main.ts");
        assert_eq!(citation_label("/"), "File");
        assert_eq!(citation_label(""), "File");
        assert_eq!(citation_label("///"), "File");
    }

    #[test]
    fn markdown_destination_path_prefixes_only_unrecognized_relative_paths() {
        assert_eq!(markdown_destination_path("src/main.ts"), "src/main.ts");
        assert_eq!(markdown_destination_path("notes.txt"), "notes.txt");
        assert_eq!(
            markdown_destination_path("/workspace/a.txt"),
            "/workspace/a.txt"
        );
        assert_eq!(
            markdown_destination_path("https://example.com/a.ts"),
            "https://example.com/a.ts"
        );
        assert_eq!(
            markdown_destination_path("C:\\work\\a.ts"),
            "C:\\work\\a.ts"
        );
        assert_eq!(
            markdown_destination_path("\\\\server\\share\\a.ts"),
            "\\\\server\\share\\a.ts"
        );
        assert_eq!(markdown_destination_path("~/notes.md"), "~/notes.md");
        assert_eq!(
            markdown_destination_path("reports/100% #1? draft.md"),
            "./reports/100%25 %231%3F draft.md"
        );
        assert_eq!(
            markdown_destination_path("weird/file%.md"),
            "./weird/file%25.md"
        );
        assert_eq!(
            markdown_destination_path("reports/a b/c.txt"),
            "reports/a b/c.txt"
        );
        assert_eq!(
            markdown_destination_path("docs/elided/.../a.ts"),
            "./docs/elided/.../a.ts"
        );
    }

    #[test]
    fn markdown_escaping_covers_every_special_character() {
        assert_eq!(
            markdown_label("a\\b[c]d*e_f`g<h&i"),
            "a\\\\b\\[c\\]d\\*e\\_f\\`g\\<h\\&i"
        );
        assert_eq!(markdown_label("plain text"), "plain text");
        assert_eq!(
            markdown_destination("a\\b&c<d>e\rf\ng"),
            "a%5Cb%26c%3Cd%3Ee%0Df%0Ag"
        );
        assert_eq!(markdown_destination("plain"), "plain");
    }
}
