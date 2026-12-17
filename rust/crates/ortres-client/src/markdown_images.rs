//! Markdown image source classification, ported from
//! `packages/client-runtime/src/markdownImages.ts`,
//! `packages/shared/src/markdownLinks.ts` and `parseFileUrlHref` in
//! `packages/shared/src/fileLinks.ts`.

use ortres_paths::{
    is_network_path, is_windows_absolute_path, strip_slash_prefixed_windows_drive,
    workspace_relative_file_path,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownImageSource {
    Direct {
        uri: String,
    },
    /// `relative` is `true` only where TypeScript sets `relative: true`.
    WorkspaceFile {
        path: String,
        relative: bool,
    },
    Blocked,
}

fn is_js_trim_char(value: char) -> bool {
    matches!(
        value,
        '\u{0009}'..='\u{000D}'
            | ' '
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_trim_char)
}

fn starts_with_ascii_ci(value: &str, prefix: &str) -> bool {
    value
        .as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn is_path_sep(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

fn is_path_sep_char(value: char) -> bool {
    value == '/' || value == '\\'
}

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
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let mut decoded = Vec::new();
            while index < bytes.len() && bytes[index] == b'%' {
                let high = hex_value(*bytes.get(index + 1)?)?;
                let low = hex_value(*bytes.get(index + 2)?)?;
                decoded.push((high << 4) | low);
                index += 3;
            }
            let run = std::str::from_utf8(&decoded).ok()?;
            out.push_str(run);
        } else {
            let rest = value.get(index..)?;
            let character = rest.chars().next()?;
            out.push(character);
            index += character.len_utf8();
        }
    }
    Some(out)
}

pub fn safe_decode_uri_component(value: &str) -> String {
    match decode_uri_component(value) {
        Some(decoded) => decoded,
        None => value.to_string(),
    }
}

pub fn normalize_markdown_link_destination(value: &str) -> &str {
    let trimmed = js_trim(value);
    if trimmed.len() >= 2 && trimmed.starts_with('<') && trimmed.ends_with('>') {
        return trimmed.get(1..trimmed.len() - 1).unwrap_or(trimmed);
    }
    trimmed
}

pub fn split_markdown_link_search_and_hash(value: &str) -> (&str, &str) {
    let path_with_search = match value.find('#') {
        Some(index) => value.get(..index).unwrap_or(value),
        None => value,
    };
    let hash = match value.find('#') {
        Some(index) => value.get(index..).unwrap_or(""),
        None => "",
    };
    let path = match path_with_search.find('?') {
        Some(index) => path_with_search.get(..index).unwrap_or(path_with_search),
        None => path_with_search,
    };
    (path, hash)
}

fn is_drive_pipe(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b'|'
}

fn is_drive_letter(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && (bytes[1] == b':' || bytes[1] == b'|')
}

fn is_normalized_drive(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn is_dot_segment(value: &str) -> bool {
    value == "." || value.eq_ignore_ascii_case("%2e")
}

fn is_dotdot_segment(value: &str) -> bool {
    value == ".."
        || value.eq_ignore_ascii_case(".%2e")
        || value.eq_ignore_ascii_case("%2e.")
        || value.eq_ignore_ascii_case("%2e%2e")
}

fn is_forbidden_host_char(value: char) -> bool {
    value <= '\u{20}'
        || value == '\u{7F}'
        || matches!(
            value,
            '#' | '%' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|'
        )
}

fn normalize_host(decoded: &str) -> Option<String> {
    if !decoded.is_ascii() || decoded.starts_with('[') {
        return None;
    }
    let lower = decoded.to_ascii_lowercase();
    if lower.starts_with("0x") {
        return None;
    }
    if decoded
        .chars()
        .all(|character| character.is_ascii_digit() || character == '.')
    {
        return None;
    }
    if decoded.chars().any(is_forbidden_host_char) {
        return None;
    }
    Some(lower)
}

const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

fn percent_encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for character in segment.chars() {
        let encode = character <= '\u{20}'
            || character == '\u{7F}'
            || !character.is_ascii()
            || matches!(character, '"' | '#' | '<' | '>' | '?' | '`' | '{' | '}');
        if encode {
            let mut buffer = [0u8; 4];
            for byte in character.encode_utf8(&mut buffer).as_bytes() {
                out.push('%');
                out.push(HEX_DIGITS[usize::from(byte >> 4)] as char);
                out.push(HEX_DIGITS[usize::from(byte & 0x0F)] as char);
            }
        } else {
            out.push(character);
        }
    }
    out
}

pub fn parse_file_url_href(href: &str) -> Option<(String, String)> {
    if !starts_with_ascii_ci(js_trim(href), "file:") {
        return None;
    }
    let cleaned: String = href
        .trim_matches(|character: char| character <= '\u{20}')
        .chars()
        .filter(|character| !matches!(character, '\t' | '\n' | '\r'))
        .collect();
    if !starts_with_ascii_ci(&cleaned, "file:") {
        return None;
    }
    let after_scheme = cleaned.get(5..)?;
    let (before_hash, hash) = match after_scheme.find('#') {
        Some(index) => {
            let fragment = after_scheme.get(index + 1..)?;
            let hash = if fragment.is_empty() {
                String::new()
            } else {
                format!("#{fragment}")
            };
            (after_scheme.get(..index)?, hash)
        }
        None => (after_scheme, String::new()),
    };
    let rest = match before_hash.find('?') {
        Some(index) => before_hash.get(..index)?,
        None => before_hash,
    };

    let mut host: Option<String> = None;
    let path_area: String;
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && is_path_sep(bytes[0]) && is_path_sep(bytes[1]) {
        let after = rest.get(2..)?;
        let after_bytes = after.as_bytes();
        let host_end = after_bytes
            .iter()
            .position(|byte| is_path_sep(*byte))
            .unwrap_or(after_bytes.len());
        let host_candidate = after.get(..host_end)?;
        let remainder = after.get(host_end..)?;
        if is_drive_letter(host_candidate) {
            path_area = format!("{host_candidate}{remainder}");
        } else {
            let decoded = decode_uri_component(host_candidate)?;
            if decoded.is_empty() || decoded.eq_ignore_ascii_case("localhost") {
                path_area = remainder.to_string();
            } else {
                host = Some(normalize_host(&decoded)?);
                path_area = remainder.to_string();
            }
        }
    } else {
        path_area = rest.to_string();
    }

    let path_bytes = path_area.as_bytes();
    let path_tail = if path_bytes.first().is_some_and(|byte| is_path_sep(*byte)) {
        path_area.get(1..)?
    } else {
        path_area.as_str()
    };
    let segments: Vec<&str> = path_tail.split(is_path_sep_char).collect();
    let trailing_dot = segments
        .last()
        .is_some_and(|segment| is_dot_segment(segment) || is_dotdot_segment(segment));
    let mut kept: Vec<String> = Vec::new();
    for segment in segments {
        if is_dot_segment(segment) {
            continue;
        }
        if is_dotdot_segment(segment) {
            if !(kept.len() == 1 && is_normalized_drive(&kept[0])) {
                kept.pop();
            }
            continue;
        }
        let normalized = if kept.is_empty() && is_drive_pipe(segment) {
            format!("{}:", segment.get(..1)?)
        } else {
            segment.to_string()
        };
        kept.push(percent_encode_segment(&normalized));
    }
    if trailing_dot {
        kept.push(String::new());
    }
    let pathname = format!("/{}", kept.join("/"));
    let path = match &host {
        Some(name) => format!("\\\\{name}{}", pathname.replace('/', "\\")),
        None => pathname,
    };
    Some((strip_slash_prefixed_windows_drive(&path).to_string(), hash))
}

fn markdown_destination_host_path(source: &str) -> Option<String> {
    if starts_with_ascii_ci(source, "file:") {
        let (path, _hash) = parse_file_url_href(source)?;
        let decoded = safe_decode_uri_component(&path);
        return Some(strip_slash_prefixed_windows_drive(&decoded).to_string());
    }
    let (path, _hash) = split_markdown_link_search_and_hash(source);
    let decoded = safe_decode_uri_component(path);
    Some(strip_slash_prefixed_windows_drive(&decoded).to_string())
}

fn join_workspace_path(workspace_root: &str, relative_path: &str) -> String {
    let separator = if is_windows_absolute_path(workspace_root) {
        '\\'
    } else {
        '/'
    };
    let root = workspace_root.trim_end_matches(is_path_sep_char);
    let path: String = relative_path
        .chars()
        .map(|character| {
            if is_path_sep_char(character) {
                separator
            } else {
                character
            }
        })
        .collect();
    let path = path.trim_start_matches(is_path_sep_char);
    format!("{root}{separator}{path}")
}

fn host_file_source(path: String, workspace_root: Option<&str>) -> MarkdownImageSource {
    if is_network_path(&path) && workspace_relative_file_path(&path, workspace_root).is_none() {
        MarkdownImageSource::Blocked
    } else {
        MarkdownImageSource::WorkspaceFile {
            path,
            relative: false,
        }
    }
}

fn is_direct_image_source(source: &str) -> bool {
    source.starts_with("//")
        || starts_with_ascii_ci(source, "http:")
        || starts_with_ascii_ci(source, "https:")
        || starts_with_ascii_ci(source, "data:")
        || starts_with_ascii_ci(source, "blob:")
}

fn has_uri_scheme(value: &str) -> bool {
    let bytes = value.as_bytes();
    if !bytes.first().is_some_and(|byte| byte.is_ascii_alphabetic()) {
        return false;
    }
    let mut index = 1;
    while let Some(byte) = bytes.get(index) {
        if *byte == b':' {
            return true;
        }
        if !(*byte).is_ascii_alphanumeric() && !matches!(*byte, b'+' | b'.' | b'-') {
            return false;
        }
        index += 1;
    }
    false
}

pub fn classify_markdown_image_source(
    value: Option<&str>,
    workspace_root: Option<&str>,
) -> MarkdownImageSource {
    let Some(value) = value else {
        return MarkdownImageSource::Blocked;
    };
    let source = normalize_markdown_link_destination(value);
    if source.is_empty() || source.starts_with('#') || source.starts_with('?') {
        return MarkdownImageSource::Blocked;
    }
    if is_direct_image_source(source) {
        return MarkdownImageSource::Direct {
            uri: source.to_string(),
        };
    }
    let Some(path) = markdown_destination_host_path(source) else {
        return MarkdownImageSource::Blocked;
    };
    if starts_with_ascii_ci(source, "file:") {
        return host_file_source(path, workspace_root);
    }
    if path.is_empty() {
        return MarkdownImageSource::Blocked;
    }
    if path.starts_with('/') || is_windows_absolute_path(&path) {
        return host_file_source(path, workspace_root);
    }
    if has_uri_scheme(&path) || path.starts_with("~/") || path.starts_with("~\\") {
        return MarkdownImageSource::Blocked;
    }
    let Some(root) = workspace_root.filter(|root| !root.is_empty()) else {
        return MarkdownImageSource::Blocked;
    };
    MarkdownImageSource::WorkspaceFile {
        path: join_workspace_path(root, &path),
        relative: true,
    }
}

pub fn markdown_image_source_fragment(source: &str) -> String {
    split_markdown_link_search_and_hash(normalize_markdown_link_destination(source))
        .1
        .to_string()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn w(path: &str) -> MarkdownImageSource {
        MarkdownImageSource::WorkspaceFile {
            path: path.to_string(),
            relative: false,
        }
    }

    fn r(path: &str) -> MarkdownImageSource {
        MarkdownImageSource::WorkspaceFile {
            path: path.to_string(),
            relative: true,
        }
    }

    fn d(uri: &str) -> MarkdownImageSource {
        MarkdownImageSource::Direct {
            uri: uri.to_string(),
        }
    }

    #[test]
    fn classifies_markdown_image_sources_like_typescript() {
        let share = r"\\server\share\project";
        let cases: &[(Option<&str>, Option<&str>, MarkdownImageSource)] = &[
            (
                Some("images/result.png"),
                Some("/workspace/project"),
                r("/workspace/project/images/result.png"),
            ),
            (
                Some(r"images\result.png"),
                Some(r"C:\Users\dara\project"),
                r(r"C:\Users\dara\project\images\result.png"),
            ),
            (
                Some("file:///workspace/project/image%20one.png"),
                None,
                w("/workspace/project/image one.png"),
            ),
            (
                Some("file://server/share/image.png"),
                Some(r"\\server\share"),
                w(r"\\server\share\image.png"),
            ),
            (Some("image.png"), None, MarkdownImageSource::Blocked),
            (
                Some("javascript:alert(1)"),
                None,
                MarkdownImageSource::Blocked,
            ),
            (Some("file://%"), None, MarkdownImageSource::Blocked),
            (
                Some("file://attacker.test/share/cat.jpg"),
                Some(share),
                MarkdownImageSource::Blocked,
            ),
            (
                Some(r"\\attacker.test\share\cat.jpg"),
                Some(share),
                MarkdownImageSource::Blocked,
            ),
            (
                Some(r"/\attacker.test\share\cat.jpg"),
                Some(share),
                MarkdownImageSource::Blocked,
            ),
            (
                Some(r"file:/%5Cattacker.test%5Cshare%5Ccat.jpg"),
                Some(share),
                MarkdownImageSource::Blocked,
            ),
            (
                Some(r"\\server\other\cat.jpg"),
                Some(share),
                MarkdownImageSource::Blocked,
            ),
            (
                Some(r"\\server\share\project\a.png"),
                Some(share),
                w(r"\\server\share\project\a.png"),
            ),
            (
                Some("https://x.test/a.png"),
                None,
                d("https://x.test/a.png"),
            ),
            (Some("HTTP://x/a.png"), None, d("HTTP://x/a.png")),
            (
                Some("data:image/png;base64,AA"),
                None,
                d("data:image/png;base64,AA"),
            ),
            (Some("blob:abc"), None, d("blob:abc")),
            (Some("//cdn.test/a.png"), None, d("//cdn.test/a.png")),
            (Some("<images/a b.png>"), Some("/w"), r("/w/images/a b.png")),
            (
                Some("  ./img/a.png?x=1#frag  "),
                Some("/w/"),
                r("/w/./img/a.png"),
            ),
            (Some("#top"), Some("/w"), MarkdownImageSource::Blocked),
            (Some("?q"), Some("/w"), MarkdownImageSource::Blocked),
            (Some(""), Some("/w"), MarkdownImageSource::Blocked),
            (Some("?#"), Some("/w"), MarkdownImageSource::Blocked),
            (Some("#"), Some("/w"), MarkdownImageSource::Blocked),
            (None, Some("/w"), MarkdownImageSource::Blocked),
            (Some("~/a.png"), Some("/w"), MarkdownImageSource::Blocked),
            (Some(r"~\a.png"), Some("/w"), MarkdownImageSource::Blocked),
            (Some("mailto:x"), Some("/w"), MarkdownImageSource::Blocked),
            (Some("/abs/a.png"), None, w("/abs/a.png")),
            (Some(r"C:\x\a.png"), None, w(r"C:\x\a.png")),
            (Some("/C:/x/a.png"), None, w("C:/x/a.png")),
            (Some("a%20b.png"), Some("/w"), r("/w/a b.png")),
            (Some("a%zz.png"), Some("/w"), r("/w/a%zz.png")),
            (
                Some("/images/../../etc/a.png"),
                Some("/w"),
                w("/images/../../etc/a.png"),
            ),
            (Some("%2Fetc"), Some("/w"), w("/etc")),
            (Some("./"), Some("/w"), r("/w/./")),
            (Some(r"img\\a.png"), Some(r"/w\"), r("/w/img//a.png")),
            (Some("img/a.png"), Some(r"C:\w\"), r(r"C:\w\img\a.png")),
            (Some("file:///C:/Users/a.png"), None, w("C:/Users/a.png")),
            (Some("file:///c|/x.png"), None, w("c:/x.png")),
            (Some("file:x.png"), None, w("/x.png")),
            (Some("file:/a/../b/./c.png"), None, w("/b/c.png")),
            (Some("FILE:///A.PNG"), None, w("/A.PNG")),
            (Some("file://LOCALHOST/x.png"), None, w("/x.png")),
            (Some("file:///a b.png"), None, w("/a b.png")),
            (Some("file:///%C3%A9.png"), None, w("/é.png")),
            (Some("file:///é.png"), None, w("/é.png")),
            (Some("file:///a?q=1#h"), None, w("/a")),
            (Some("file:"), None, w("/")),
            (Some("file://host"), None, MarkdownImageSource::Blocked),
            (Some("file://a b/x"), None, MarkdownImageSource::Blocked),
            (Some("file:///%zz"), None, w("/%zz")),
        ];
        for (source, root, expected) in cases {
            assert_eq!(
                classify_markdown_image_source(*source, *root),
                *expected,
                "classifying {source:?} with root {root:?}"
            );
        }
    }

    #[test]
    fn parses_file_urls_like_whatwg() {
        let cases: &[(&str, Option<(&str, &str)>)] = &[
            (
                "file://server/share/image.png",
                Some((r"\\server\share\image.png", "")),
            ),
            ("file://Server/x", Some((r"\\server\x", ""))),
            ("file://C:/x.png", Some(("C:/x.png", ""))),
            ("file:C:/x.png", Some(("C:/x.png", ""))),
            ("file:///a/%2e%2e/b.png", Some(("/b.png", ""))),
            (r"file:\\srv\sh\x.png", Some((r"\\srv\sh\x.png", ""))),
            ("file://a%41/x", Some((r"\\aa\x", ""))),
            ("file://", Some(("/", ""))),
            ("file:///a#b", Some(("/a", "#b"))),
            ("file:///x\t.png", Some(("/x.png", ""))),
            ("file:////srv/x", Some(("//srv/x", ""))),
            ("file:///é.png", Some(("/%C3%A9.png", ""))),
            ("file://host", Some((r"\\host\", ""))),
            ("file://%", None),
            ("file://a b/x", None),
            ("file://a:80/x", None),
            ("file://a@b/x", None),
            ("https://x", None),
        ];
        for (href, expected) in cases {
            let actual = parse_file_url_href(href);
            let expected_owned = expected.map(|(path, hash)| (path.to_string(), hash.to_string()));
            assert_eq!(actual, expected_owned, "parsing {href:?}");
        }
    }

    #[test]
    fn extracts_the_fragment_like_typescript() {
        let cases = [
            ("a.png#frag", "#frag"),
            ("<a.png#x y>", "#x y"),
            ("a.png?x#y#z", "#y#z"),
            (" a ", ""),
            ("#only", "#only"),
            ("a?b", ""),
        ];
        for (source, expected) in cases {
            assert_eq!(markdown_image_source_fragment(source), expected);
        }
    }
}
