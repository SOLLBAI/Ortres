//! The file a message link names, from `resolveMarkdownFileLink` in
//! `packages/shared/src/markdownLinks.ts`.

use ortres_paths::{
    is_absolute_path, is_network_path, is_windows_absolute_path, workspace_relative_file_path,
};

use crate::codex_file_citations::{
    POSIX_FILE_ROOT_PREFIXES, has_file_extension, has_position_suffix, has_relative_prefix,
    is_extensionless_file_name, markdown_file_link_parts, strip_position_suffix,
};
use crate::js_text::is_js_space;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilePosition {
    pub path: String,
    pub line: Option<u32>,
    pub column: Option<u32>,
}

fn number(text: &str) -> Option<u32> {
    text.parse().ok().filter(|value| *value > 0)
}

/// `7`, `7:3` or `7-9`; the end of a range is not where an editor opens.
fn position(text: &str) -> (Option<u32>, Option<u32>) {
    match text.split_once(':') {
        Some((line, column)) => (number(line), number(column)),
        None => (number(text.split('-').next().unwrap_or(text)), None),
    }
}

/// `#L7`, `#L7C3` or `#L7-L9`.
fn hash_position(hash: &str) -> Option<(Option<u32>, Option<u32>)> {
    let upper = hash.to_ascii_uppercase();
    let rest = upper.strip_prefix("#L")?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if let Some((line, column)) = rest.split_once('C') {
        return (digits(line) && digits(column)).then(|| (number(line), number(column)));
    }
    let (line, end) = match rest.split_once('-') {
        Some((line, end)) => (line, end.strip_prefix('L').unwrap_or(end)),
        None => (rest, rest),
    };
    (digits(line) && digits(end)).then(|| (number(line), None))
}

/// `parseMarkdownFileLink`
pub fn parse_markdown_file_link(href: &str) -> Option<FilePosition> {
    let (authored, hash) = markdown_file_link_parts(href)?;
    let path = strip_position_suffix(&authored);
    let (line, column) = match authored.get(path.len() + 1..) {
        Some(suffix) => {
            // `strip_position_suffix` takes only the last number of `:7:3`.
            let before = strip_position_suffix(path);
            match path.get(before.len() + 1..) {
                Some(line) if !line.contains('-') && !suffix.contains('-') => {
                    return Some(FilePosition {
                        path: before.to_owned(),
                        line: number(line),
                        column: number(suffix),
                    });
                }
                _ => position(suffix),
            }
        }
        None => hash_position(&hash).unwrap_or_default(),
    };
    Some(FilePosition {
        path: path.to_owned(),
        line,
        column,
    })
}

/// One of `absoluteFilePathMatches`; `index` is a byte index into the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbsoluteFilePathMatch {
    pub index: usize,
    pub path: String,
}

/// `source` without the punctuation that ends its sentence or closes what surrounds it.
fn trimmed_prose_path(source: &str) -> &str {
    let balance = |open: char, close: char| {
        source.chars().fold(0_i64, |depth, character| {
            depth + i64::from(character == open) - i64::from(character == close)
        })
    };
    let mut parentheses = balance('(', ')');
    let mut brackets = balance('[', ']');
    source.trim_end_matches(|character| match character {
        ')' if parentheses < 0 => {
            parentheses += 1;
            true
        }
        ']' if brackets < 0 => {
            brackets += 1;
            true
        }
        character => ".,;!?:".contains(character),
    })
}

fn is_prose_file_path(path: &str) -> bool {
    let has_position = has_position_suffix(path);
    let is_rooted = POSIX_FILE_ROOT_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix));
    // Prose ends a path at whitespace, so `/Users/me/Library/Application Support/...` must not link.
    let basename = path.rsplit('/').next().unwrap_or(path);
    (is_rooted || has_position)
        && (has_position || has_file_extension(basename) || is_extensionless_file_name(basename))
        && parse_markdown_file_link(path).is_some()
}

/// `absoluteFilePathMatches`: bare prose paths need a filesystem root or a position, so
/// `/api/users.json` stays a route, and a file-shaped last segment.
pub fn absolute_file_path_matches(text: &str) -> Vec<AbsoluteFilePathMatch> {
    let ends_path = |character: char| is_js_space(character) || "<>\"'`".contains(character);
    let mut matches = Vec::new();
    let mut index = 0;
    let mut previous: Option<char> = None;
    let mut rest = text;
    while let Some(character) = rest.chars().next() {
        let opens = previous.is_none_or(|before| is_js_space(before) || "([\"'".contains(before));
        let length = if character == '/' && opens {
            rest.find(ends_path).unwrap_or(rest.len())
        } else {
            1
        };
        let mut taken = character.len_utf8();
        if length > 1 {
            let source = &rest[..length];
            taken = length;
            let path = trimmed_prose_path(source);
            // Trimming `/tmp/a/....` to `/tmp/a/` would hide its elided segment.
            let is_elided = path.ends_with('/') && source[path.len()..].starts_with("...");
            if !is_elided && is_prose_file_path(path) {
                matches.push(AbsoluteFilePathMatch {
                    index,
                    path: path.to_owned(),
                });
            }
        }
        let (consumed, after) = rest.split_at(taken);
        index += consumed.len();
        previous = consumed.chars().next_back();
        rest = after;
    }
    matches
}

fn is_windows_style(path: &str) -> bool {
    is_windows_absolute_path(path)
}

fn join(base: &str, next: &str) -> String {
    let base_end = base.trim_end_matches(['\\', '/']);
    if is_windows_style(base) {
        format!("{base_end}\\{}", next.replace('/', "\\"))
    } else {
        format!("{base_end}/{}", next.trim_start_matches('/'))
    }
}

/// `inferHomeFromCwd`
fn home_of(folder: &str) -> Option<&str> {
    let (prefix, rest) = if is_windows_style(folder) {
        let users = folder.get(3..)?.get(..5)?;
        if !users.eq_ignore_ascii_case("users") {
            return None;
        }
        folder.split_at_checked(9)?
    } else {
        ["/Users/", "/home/"].iter().find_map(|root| {
            folder
                .starts_with(root)
                .then(|| folder.split_at(root.len()))
        })?
    };
    let name = rest.find(['\\', '/']).unwrap_or(rest.len());
    (name > 0).then(|| &folder[..prefix.len() + name])
}

/// The file as an absolute path on the server's computer. `None` for a link that names no file,
/// and for a relative one while the workspace folder is unknown.
pub fn resolve_markdown_file_link(href: &str, workspace: Option<&str>) -> Option<FilePosition> {
    let mut link = parse_markdown_file_link(href)?;
    if is_absolute_path(&link.path) && !has_relative_prefix(&link.path) {
        // Opening a network path makes Windows sign in to its host with the user's credentials,
        // so only the project's own share is a file link.
        let foreign = is_network_path(&link.path)
            && workspace_relative_file_path(&link.path, workspace).is_none();
        return (!foreign).then_some(link);
    }
    let workspace = workspace?;
    link.path = match link.path.strip_prefix("~/") {
        Some(rest) => join(home_of(workspace)?, rest),
        None => {
            let mut rest = link.path.as_str();
            while let Some(shorter) = rest.strip_prefix("./") {
                rest = shorter;
            }
            join(workspace, rest)
        }
    };
    Some(link)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn target(href: &str, workspace: Option<&str>) -> Option<String> {
        let link = resolve_markdown_file_link(href, workspace)?;
        let mut out = link.path;
        for part in [link.line, link.column].into_iter().flatten() {
            out.push_str(&format!(":{part}"));
        }
        Some(out)
    }

    #[test]
    fn reads_positions_from_suffixes_and_anchors() {
        for (href, path, line, column) in [
            ("Makefile", "Makefile", None, None),
            ("Dockerfile:8", "Dockerfile", Some(8), None),
            (
                "/repo/src/http.ts:42-64",
                "/repo/src/http.ts",
                Some(42),
                None,
            ),
            (
                "/repo/src/http.ts#L42-L64",
                "/repo/src/http.ts",
                Some(42),
                None,
            ),
            (
                "/Users/j/p/main.ts#L42C7",
                "/Users/j/p/main.ts",
                Some(42),
                Some(7),
            ),
            (
                "/Users/j/p/main.ts:42:7",
                "/Users/j/p/main.ts",
                Some(42),
                Some(7),
            ),
            ("C:%5Crepo%5Cimage.png", "C:\\repo\\image.png", None, None),
            (
                "</D:/P/t3code/Chat.tsx:1>",
                "D:/P/t3code/Chat.tsx",
                Some(1),
                None,
            ),
            ("file://localhost/home/me/n.md", "/home/me/n.md", None, None),
            (
                "pastexam/線性代數/exam_易志偉.pdf",
                "pastexam/線性代數/exam_易志偉.pdf",
                None,
                None,
            ),
        ] {
            let link = parse_markdown_file_link(href).expect(href);
            assert_eq!(
                (&*link.path, link.line, link.column),
                (path, line, column),
                "{href}"
            );
        }
    }

    #[test]
    fn leaves_what_names_no_file() {
        for href in [
            "https://example.com/docs",
            "/chat/settings#L3",
            "TODO:12",
            "patches",
            "me@example.com",
            "foo(bar)",
            "$HOME",
            "/tmp/claude-1000/...",
            "/tmp/claude-1000/....:12",
            "\\foo.ts",
            "//cdn.example.com/clip.mp4",
            "mailto:me@example.com",
            "#top",
        ] {
            assert_eq!(parse_markdown_file_link(href), None, "{href}");
        }
    }

    #[test]
    fn resolves_against_the_workspace() {
        let windows = Some("C:\\repo");
        let posix = Some("/Users/julius/project");
        for (href, workspace, expected) in [
            ("src/Example.cs", windows, Some("C:\\repo\\src\\Example.cs")),
            (
                "src\\Example.cs:3",
                windows,
                Some("C:\\repo\\src\\Example.cs:3"),
            ),
            (
                "src%5CExample.cs",
                windows,
                Some("C:\\repo\\src\\Example.cs"),
            ),
            ("patches/", posix, Some("/Users/julius/project/patches/")),
            (
                "./foo%5Cbar.ts",
                posix,
                Some("/Users/julius/project/foo\\bar.ts"),
            ),
            (
                "script.ts:10",
                posix,
                Some("/Users/julius/project/script.ts:10"),
            ),
            ("~/notes.md", posix, Some("/Users/julius/notes.md")),
            (
                "~/notes.md",
                Some("C:\\Users\\me\\repo"),
                Some("C:\\Users\\me\\notes.md"),
            ),
            ("src/a.ts", None, None),
            ("/D:/P/Open.tsx#L69", None, Some("D:/P/Open.tsx:69")),
            (
                "file:///Users/j/file%2520name.md",
                None,
                Some("/Users/j/file%20name.md"),
            ),
            (
                "file:///c%3A/Users/x/shot.png",
                None,
                Some("c:/Users/x/shot.png"),
            ),
        ] {
            assert_eq!(target(href, workspace).as_deref(), expected, "{href}");
        }
    }

    #[test]
    fn links_a_network_path_only_inside_the_projects_share() {
        let share = Some("\\\\server\\share");
        assert_eq!(
            target("file://server/share/image.svg", share).as_deref(),
            Some("\\\\server\\share\\image.svg")
        );
        for href in ["file://attacker.test/s/x.ts", "\\\\attacker.test\\s\\x.ts"] {
            assert_eq!(target(href, share), None, "{href}");
        }
    }
}
