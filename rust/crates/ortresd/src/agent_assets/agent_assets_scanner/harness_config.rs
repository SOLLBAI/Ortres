//! MCP servers in the configuration files of the harnesses. A change touches only the entry it is
//! about: these files are the user's own, with comments and settings of their own.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};

/// A `"key": value` of a JSON object, as places in the text.
struct Member {
    key: String,
    start: usize,
    value: Range<usize>,
    comma: Option<usize>,
}

/// The place after spaces and comments.
fn skip_space(text: &str, mut at: usize) -> usize {
    loop {
        let rest = text.get(at..).unwrap_or_default();
        let trimmed = rest.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
        at += rest.len() - trimmed.len();
        let comment = if trimmed.starts_with("//") {
            trimmed.find('\n').unwrap_or(trimmed.len())
        } else if trimmed.starts_with("/*") {
            trimmed.find("*/").map_or(trimmed.len(), |end| end + 2)
        } else {
            return at;
        };
        at += comment;
    }
}

/// The end of the string that starts at `at`.
fn string_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut next = at + 1;
    loop {
        match bytes.get(next)? {
            b'\\' => next += 2,
            b'"' => return Some(next + 1),
            _ => next += 1,
        }
    }
}

fn value_end(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    match bytes.get(at)? {
        b'"' => return string_end(text, at),
        b'{' | b'[' => {}
        _ => {
            let rest = text.get(at..)?;
            let ends = |it: char| it.is_whitespace() || matches!(it, ',' | '}' | ']' | '/');
            return Some(at + rest.find(ends).unwrap_or(rest.len())).filter(|end| *end > at);
        }
    }
    let (mut depth, mut next) = (0_usize, at);
    loop {
        next = skip_space(text, next);
        match bytes.get(next)? {
            b'"' => next = string_end(text, next)?,
            b'{' | b'[' => {
                depth += 1;
                next += 1;
            }
            b'}' | b']' => {
                depth -= 1;
                next += 1;
                if depth == 0 {
                    return Some(next);
                }
            }
            _ => next += text.get(next..)?.chars().next()?.len_utf8(),
        }
    }
}

/// The members of the object that starts at `at`.
fn members(text: &str, at: usize) -> Option<Vec<Member>> {
    let bytes = text.as_bytes();
    if bytes.get(at) != Some(&b'{') {
        return None;
    }
    let mut found = Vec::new();
    let mut next = skip_space(text, at + 1);
    while bytes.get(next)? != &b'}' {
        let start = next;
        let key_end = (bytes.get(start) == Some(&b'"'))
            .then(|| string_end(text, start))
            .flatten()?;
        let key = serde_json::from_str(text.get(start..key_end)?).ok()?;
        next = skip_space(text, key_end);
        if bytes.get(next) != Some(&b':') {
            return None;
        }
        let value = skip_space(text, next + 1);
        let end = value_end(text, value)?;
        next = skip_space(text, end);
        let comma = (bytes.get(next) == Some(&b',')).then_some(next);
        if let Some(comma) = comma {
            next = skip_space(text, comma + 1);
        }
        found.push(Member {
            key,
            start,
            value: value..end,
            comma,
        });
    }
    Some(found)
}

/// The members of the group that holds the server, and its place among them.
fn find_server(text: &str, name: &str) -> Option<(Vec<Member>, usize)> {
    let root = members(text, skip_space(text, 0))?;
    super::MCP_GROUPS.iter().find_map(|group| {
        let group = root.iter().find(|member| member.key == *group)?;
        let servers = members(text, group.value.start)?;
        let index = servers
            .iter()
            .position(|server| super::bounded(&server.key) == name)?;
        Some((servers, index))
    })
}

/// Widens a place to its whole line when nothing else is on it.
fn whole_line(text: &str, place: Range<usize>) -> Range<usize> {
    let before = text[..place.start].trim_end_matches([' ', '\t']);
    let rest = &text[place.end..];
    let after = rest.trim_start_matches([' ', '\t', '\r']);
    if (before.is_empty() || before.ends_with('\n')) && after.starts_with('\n') {
        before.len()..place.end + (rest.len() - after.len()) + 1
    } else {
        place
    }
}

/// The text without one server. `None` when the file is not as it should be.
pub fn without_server(text: &str, name: &str) -> Option<String> {
    let (servers, index) = find_server(text, name)?;
    let server = &servers[index];
    let end = server.comma.map_or(server.value.end, |comma| comma + 1);
    let place = whole_line(text, server.start..end);
    let mut changed = String::with_capacity(text.len());
    let last_comma = (server.comma.is_none() && index > 0)
        .then(|| servers[index - 1].comma)
        .flatten();
    if let Some(comma) = last_comma {
        changed.push_str(&text[..comma]);
        changed.push_str(&text[comma + 1..place.start]);
    } else {
        changed.push_str(&text[..place.start]);
    }
    changed.push_str(&text[place.end..]);
    Some(changed)
}

/// The text with one server's `enabled` set. `None` when the file is not as it should be.
pub fn with_enabled(text: &str, name: &str, enabled: bool) -> Option<String> {
    let (servers, index) = find_server(text, name)?;
    let server = &servers[index].value;
    let fields = members(text, server.start)?;
    let (place, new) = match fields.iter().find(|field| field.key == "enabled") {
        Some(field) => (field.value.clone(), enabled.to_string()),
        None => match fields.first() {
            Some(first) => {
                let line = text[..first.start].rfind('\n').map_or(0, |at| at + 1);
                let indent = &text[line..first.start];
                let gap = if line > server.start && indent.trim().is_empty() {
                    format!("\n{indent}")
                } else {
                    " ".into()
                };
                (
                    first.start..first.start,
                    format!("\"enabled\": {enabled},{gap}"),
                )
            }
            None => (server.clone(), format!("{{ \"enabled\": {enabled} }}")),
        },
    };
    Some(format!(
        "{}{new}{}",
        &text[..place.start],
        &text[place.end..]
    ))
}

/// The servers of a Codex `config.toml`, in the form of the JSON files. Only whole
/// `[mcp_servers.name]` tables are read, which is what `codex mcp add` writes.
pub fn codex_servers(text: &str) -> Value {
    static TABLE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r#"^\[\s*mcp_servers\s*\.\s*(?:"([^"]+)"|'([^']+)'|([\w-]+))\s*\]"#).ok()
    });
    static FIELD: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r#"^(command|url|enabled)\s*=\s*(?:("(?:[^"\\]|\\.)*")|'([^']*)'|(true|false))"#)
            .ok()
    });
    let mut servers = Map::new();
    let (Some(table), Some(field)) = (TABLE.as_ref(), FIELD.as_ref()) else {
        return Value::Null;
    };
    let mut current: Option<String> = None;
    let mut inside: Option<&str> = None;
    for line in text.lines().map(str::trim) {
        // A line inside a text of several lines is no setting.
        if let Some(quotes) = inside {
            if line.contains(quotes) {
                inside = None;
            }
            continue;
        }
        inside = ["\"\"\"", "'''"]
            .into_iter()
            .find(|quotes| line.matches(quotes).count() == 1);
        if let Some(found) = table.captures(line) {
            let name = (1..=3).find_map(|index| found.get(index));
            current = name.map(|name| name.as_str().to_owned());
            if let Some(name) = &current {
                servers.entry(name.as_str()).or_insert_with(|| json!({}));
            }
        } else if line.starts_with('[') {
            current = None;
        } else if let Some(name) = &current
            && let Some(found) = field.captures(line)
        {
            let quoted = found
                .get(2)
                .and_then(|it| serde_json::from_str(it.as_str()).ok());
            let plain = found.get(3).map(|it| json!(it.as_str()));
            let flag = found.get(4).map(|it| json!(it.as_str() == "true"));
            if let Some(value) = quoted.or(plain).or(flag) {
                servers[name.as_str()][&found[1]] = value;
            }
        }
    }
    json!({ "mcpServers": servers })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const KILO: &str = r#"{
  // my servers
  "mcp": {
    "docs": { "type": "remote", "url": "https://docs.test/{a}" }, // the docs
    /* local */
    "tools": {
      "type": "local",
      "command": ["node", "a.js"]
    }
  },
  "model": "x" // keep
}
"#;

    #[test]
    fn a_server_goes_and_everything_else_stays() {
        let without = without_server(KILO, "tools").unwrap();
        assert_eq!(
            without,
            r#"{
  // my servers
  "mcp": {
    "docs": { "type": "remote", "url": "https://docs.test/{a}" } // the docs
    /* local */
  },
  "model": "x" // keep
}
"#
        );
        let without = without_server(KILO, "docs").unwrap();
        assert!(without.contains("// my servers") && without.contains("// the docs"));
        assert!(!without.contains("docs.test") && without.contains("\"tools\""));
        assert_eq!(without_server(KILO, "other"), None);
        assert_eq!(without_server("{ \"mcp\": {", "docs"), None);
        let one_line = r#"{"mcpServers":{"a":{"command":"x"},"b":{}},"n":1}"#;
        assert_eq!(
            without_server(one_line, "b").unwrap(),
            r#"{"mcpServers":{"a":{"command":"x"}},"n":1}"#
        );
        assert_eq!(
            without_server(one_line, "a").unwrap(),
            r#"{"mcpServers":{"b":{}},"n":1}"#
        );
    }

    #[test]
    fn a_server_is_switched_in_place() {
        let off = with_enabled(KILO, "tools", false).unwrap();
        assert!(off.contains("\"tools\": {\n      \"enabled\": false,\n      \"type\""));
        let on = with_enabled(&off, "tools", true).unwrap();
        assert_eq!(on, off.replace("\"enabled\": false", "\"enabled\": true"));
        let docs = with_enabled(KILO, "docs", false).unwrap();
        assert!(docs.contains("{ \"enabled\": false, \"type\": \"remote\""));
        let empty = with_enabled(r#"{"mcp":{"a":{}}}"#, "a", false).unwrap();
        assert_eq!(empty, r#"{"mcp":{"a":{ "enabled": false }}}"#);
    }

    #[test]
    fn servers_of_codex_are_read_from_their_tables() {
        let config = r#"
model = "x"
notes = """
[mcp_servers.fake]
"""
[mcp_servers.docs]
command = "npx"
args = ["-y", "docs"]
[mcp_servers.docs.env]
command = "no"
[mcp_servers."my server"]
url = 'https://a.test'
enabled = false
[other]
url = "no"
"#;
        assert_eq!(
            codex_servers(config),
            json!({ "mcpServers": {
                "docs": { "command": "npx" },
                "my server": { "url": "https://a.test", "enabled": false },
            } })
        );
    }
}
