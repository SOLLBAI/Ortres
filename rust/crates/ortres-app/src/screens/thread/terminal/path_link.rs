//! A file path in the output, as the web app finds one (`terminal-links.ts`): what an editor
//! opens, with its line and column, including quoted paths with spaces and Python tracebacks.

use ortres_shared::file_links::split_file_path_position;

use super::screen::{At, Screen};

/// The path under `at` as an editor of the server takes it, seen from `cwd`.
pub fn path_at(screen: &Screen, at: At, cwd: &str) -> Option<String> {
    let (rows, cols) = screen.size();
    let vt = screen.vt();
    // A long path runs on over the next lines.
    let (mut first, mut last) = (at.0, at.0);
    while first > 0 && vt.row_wrapped(first - 1) {
        first -= 1;
    }
    while last + 1 < rows && vt.row_wrapped(last) {
        last += 1;
    }
    let mut line = Vec::new();
    let mut clicked = 0;
    for row in first..=last {
        for col in 0..cols {
            let cell = vt.cell(row, col)?;
            if (row, col) == at {
                clicked = line.len();
            }
            if !cell.is_wide_continuation() {
                line.push(cell.contents().chars().next().unwrap_or(' '));
            }
        }
    }
    Some(resolve(&path_around(&line, clicked)?, cwd))
}

fn is_quote(c: char) -> bool {
    matches!(c, '"' | '\'' | '`')
}

fn is_number(it: &str) -> bool {
    !it.is_empty() && it.bytes().all(|b| b.is_ascii_digit())
}

/// The path inside the quotes around `at`, with a position that follows the closing quote:
/// `":line:col"` or Python's `", line N` / Gradle's `' line: N`.
fn quoted_path_around(line: &[char], at: usize) -> Option<String> {
    let mut index = 0;
    while index < line.len() {
        let quote = line[index];
        if !is_quote(quote) {
            index += 1;
            continue;
        }
        let Some(offset) = line[index + 1..].iter().position(|c| *c == quote) else {
            break;
        };
        let close = index + 1 + offset;
        if at >= index && at <= close {
            let content: String = line[index + 1..close].iter().collect();
            if content.is_empty() || content.contains("://") {
                return None;
            }
            let after: String = line[close + 1..].iter().collect();
            let has_position = content
                .rsplit_once(':')
                .is_some_and(|(_, line)| is_number(line));
            let position = if has_position {
                String::new()
            } else if let Some(position) = quoted_position_after(&after) {
                format!(":{position}")
            } else {
                String::new()
            };
            return Some(format!("{content}{position}"));
        }
        index = close + 1;
    }
    None
}

fn quoted_position_after(after: &str) -> Option<String> {
    let after = after.trim_start();
    if let Some(rest) = after.strip_prefix(',') {
        let rest = rest.trim_start();
        if let Some(rest) = rest.strip_prefix("line") {
            let digits = rest.trim_start();
            let end = digits
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(digits.len());
            if end > 0 {
                return Some(digits[..end].to_owned());
            }
        }
        return None;
    }
    if after.starts_with('\'') {
        let rest = after[1..].trim_start();
        if let Some(rest) = rest.strip_prefix("line") {
            let rest = rest.trim_start().trim_start_matches(':').trim_start();
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            if end > 0 {
                return Some(rest[..end].to_owned());
            }
        }
        return None;
    }
    if let Some(rest) = after.strip_prefix(':') {
        let first_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if first_end == 0 {
            return None;
        }
        let mut position = rest[..first_end].to_owned();
        let rest = &rest[first_end..];
        if let Some(rest) = rest.strip_prefix(':') {
            let second_end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            if second_end > 0 {
                position.push(':');
                position.push_str(&rest[..second_end]);
            }
        }
        return Some(position);
    }
    None
}

fn path_around(line: &[char], at: usize) -> Option<String> {
    let quoted = quoted_path_around(line, at);
    if quoted.is_none() {
        let ends = |c: char| c.is_whitespace() || "\"'<>`|=".contains(c);
        if line.get(at).is_none_or(|c| ends(*c)) {
            return None;
        }
    }
    let token = if let Some(quoted) = quoted {
        quoted
    } else {
        let ends = |c: char| c.is_whitespace() || "\"'<>`|=".contains(c);
        let start = line[..at]
            .iter()
            .rposition(|c| ends(*c))
            .map_or(0, |i| i + 1);
        let end = line[at..]
            .iter()
            .position(|c| ends(*c))
            .map_or(line.len(), |i| at + i);
        line[start..end].iter().collect()
    };
    // An address is opened as one, and the end of it is no path.
    if token.contains("://") {
        return None;
    }
    if is_request_route(line, start, &token) {
        return None;
    }
    let mut text = token.trim_start_matches(['(', '[', '{', ',', ':']);
    // Compilers end `file:line:col:` with a colon, and sentences end with their marks.
    text = text.trim_end_matches(['.', ',', ';', ':', '!', '?']);
    for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
        while text.ends_with(close) && text.matches(close).count() > text.matches(open).count() {
            text = &text[..text.len() - 1];
            text = text.trim_end_matches(['.', ',', ';', ':', '!', '?']);
        }
    }
    // TypeScript writes `file(12,3)`.
    let typescript = text.strip_suffix(')').and_then(|text| {
        let (path, position) = text.rsplit_once('(')?;
        let (row, col) = position.split_once(',')?;
        (is_number(row) && is_number(col)).then(|| format!("{path}:{row}:{col}"))
    });
    let text = typescript.unwrap_or_else(|| text.to_owned());
    let position = split_file_path_position(&text, "");
    let path = position.path.as_str();
    let rooted = ["/", "~/", "./", "../"]
        .iter()
        .any(|start| path.starts_with(start))
        || is_drive(path);
    // A name alone is a path only with a line: `main.rs:3`, not `example.com`.
    let named = path.contains('/')
        || (position.line.is_some()
            && path.rsplit_once('.').is_some_and(|(name, ending)| {
                !name.is_empty() && ending.starts_with(char::is_alphabetic)
            }));
    // `user@host:repo/name` is a remote of Git.
    let remote = path
        .split_once(':')
        .is_some_and(|(host, _)| host.contains('@'));
    // Slashes and dots alone name no file.
    let holds_a_name = path.chars().any(char::is_alphanumeric);
    ((rooted || named) && holds_a_name && !remote).then_some(text)
}

fn is_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() > 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

/// `REQUEST_ROUTE_PATTERN`: `GET /api/users?id=1` logs an address, not a file.
fn is_request_route(line: &[char], token_start: usize, token: &str) -> bool {
    if !token.contains('?') || !token.contains('/') {
        return false;
    }
    let before = &line[..token_start];
    let mut end = before.len();
    while end > 0
        && (before[end - 1].is_whitespace()
            || matches!(before[end - 1], '"' | '\'' | '`' | '(' | '[' | '{' | '<'))
    {
        end -= 1;
    }
    let mut start = end;
    while start > 0
        && !before[start - 1].is_whitespace()
        && !matches!(
            before[start - 1],
            '"' | '\'' | '`' | '(' | '[' | '{' | '<' | ')' | ']' | '}' | '>' | '|' | '='
        )
    {
        start -= 1;
    }
    let word: String = before[start..end].iter().collect();
    matches!(
        word.as_str(),
        "GET"
            | "HEAD"
            | "POST"
            | "PUT"
            | "PATCH"
            | "DELETE"
            | "OPTIONS"
            | "CONNECT"
            | "TRACE"
            | "proxying"
    )
}

/// `resolvePathLinkTarget`
fn resolve(text: &str, cwd: &str) -> String {
    let position = split_file_path_position(text, "");
    let path = position.path.as_str();
    let join = |base: &str, next: &str| format!("{}/{next}", base.trim_end_matches(['/', '\\']));
    let resolved = if let Some(below) = path.strip_prefix("~/") {
        home(cwd).map_or_else(|| path.to_owned(), |home| join(&home, below))
    } else if path.starts_with('/') || path.starts_with("\\\\") || is_drive(path) {
        path.to_owned()
    } else {
        let mut below = path;
        while let Some(rest) = below.strip_prefix("./") {
            below = rest;
        }
        join(cwd, below)
    };
    match (position.line, position.column) {
        (Some(line), Some(column)) => format!("{resolved}:{line}:{column}"),
        (Some(line), None) => format!("{resolved}:{line}"),
        _ => resolved,
    }
}

/// The home folder that `cwd` is below (`inferHomeFromCwd`).
fn home(cwd: &str) -> Option<String> {
    let mut parts = cwd.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(""), Some(root @ ("Users" | "home")), Some(user)) if !user.is_empty() => {
            Some(format!("/{root}/{user}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn found(line: &str, clicked: &str) -> Option<String> {
        let at = line[..line.find(clicked).unwrap()].chars().count();
        let line: Vec<char> = line.chars().collect();
        Some(resolve(&path_around(&line, at)?, "/Users/a/shop"))
    }

    #[test]
    fn finds_paths_with_their_line_and_column() {
        for (line, clicked, path) in [
            (
                "error in src/main.rs:12:5: x",
                "main",
                "/Users/a/shop/src/main.rs:12:5",
            ),
            ("  --> ./src/lib.rs:3", "lib", "/Users/a/shop/src/lib.rs:3"),
            ("at run (/tmp/a.js:1:2)", "tmp", "/tmp/a.js:1:2"),
            (
                "src/a.ts(4,7): error TS1: x",
                "a.ts",
                "/Users/a/shop/src/a.ts:4:7",
            ),
            ("see ~/notes.md.", "notes", "/Users/a/notes.md"),
            ("main.rs:9", "main", "/Users/a/shop/main.rs:9"),
            (
                "  File \"/Users/a/shop/my project/app.py\", line 12, in <module>",
                "app.py",
                "/Users/a/shop/my project/app.py:12",
            ),
            (
                "  File \"my project/app.py\", line 42",
                "app.py",
                "/Users/a/shop/my project/app.py:42",
            ),
            (
                "  File \"src/app.py:5\", line 12",
                "app.py",
                "/Users/a/shop/src/app.py:5",
            ),
            (
                "see \"src/my project/app.py\":17:3 for details",
                "app.py",
                "/Users/a/shop/src/my project/app.py:17:3",
            ),
        ] {
            assert_eq!(found(line, clicked).as_deref(), Some(path), "{line}");
        }
    }

    #[test]
    fn request_routes_with_a_query_are_not_file_paths() {
        for (line, clicked) in [
            ("GET /api/users?id=1 200", "users"),
            ("POST /api/items?x=1", "items"),
            ("proxying /api/users?id=1", "api"),
            ("GET \"/api/users?id=1\"", "users"),
        ] {
            assert_eq!(found(line, clicked), None, "{line}");
        }
    }

    #[test]
    fn a_file_path_after_a_request_route_is_still_found() {
        for (line, clicked, path) in [
            (
                "GET /api/users?id=1 src/main.rs:3",
                "main",
                "/Users/a/shop/src/main.rs:3",
            ),
            ("POST /api/items?x=1 /tmp/a.js:1:2", "tmp", "/tmp/a.js:1:2"),
            (
                "GET /api/users?id=1 200 main.rs:9",
                "main",
                "/Users/a/shop/main.rs:9",
            ),
        ] {
            assert_eq!(found(line, clicked).as_deref(), Some(path), "{line}");
        }
    }

    #[test]
    fn leaves_words_addresses_and_remotes() {
        for (line, clicked) in [
            ("open example.com now", "example"),
            ("on localhost:3000", "localhost"),
            ("see https://a.dev/x.js:1", "a.dev"),
            ("git@github.com:acme/shop.git", "acme"),
            ("a / b", "/"),
        ] {
            assert_eq!(found(line, clicked), None, "{line}");
        }
    }
}
