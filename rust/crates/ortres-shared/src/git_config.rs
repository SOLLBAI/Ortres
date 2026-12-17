use crate::js_text::{is_js_space, js_trim};

fn git_config_lines(config_text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut pending = String::new();
    let mut quoted = false;

    for piece in config_text.split('\n') {
        let line = match piece.strip_suffix('\r') {
            Some(stripped) => stripped,
            None => piece,
        };
        let mut continued = false;
        if line.ends_with('\\') || !pending.is_empty() {
            let chars: Vec<char> = line.chars().collect();
            let mut index = 0;
            while index < chars.len() {
                let ch = chars[index];
                if ch == '\\' {
                    if index + 1 < chars.len() {
                        index += 2;
                    } else {
                        continued = true;
                        index += 1;
                    }
                } else if ch == '"' {
                    quoted = !quoted;
                    index += 1;
                } else if !quoted && (ch == '#' || ch == ';') {
                    break;
                } else {
                    index += 1;
                }
            }
        }
        if continued {
            let prefix_len = line.len().saturating_sub(1);
            pending.push_str(&line[..prefix_len]);
            continue;
        }
        if !quoted {
            let mut full = pending;
            full.push_str(line);
            lines.push(full);
        }
        pending = String::new();
        quoted = false;
    }

    if !pending.is_empty() && !quoted {
        lines.push(pending);
    }
    lines
}

fn parse_git_config_value(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    let mut quoted = false;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\\' && index + 1 < chars.len() {
            out.push(chars[index + 1]);
            index += 2;
            continue;
        }
        if ch == '"' {
            quoted = !quoted;
            index += 1;
            continue;
        }
        if !quoted && (ch == '#' || ch == ';') {
            break;
        }
        out.push(ch);
        index += 1;
    }
    js_trim(&out).to_string()
}

fn is_true_git_config_value(value: &str) -> bool {
    if matches!(value, "true" | "yes" | "on") {
        return true;
    }

    let mut rest = value;
    let negative = if let Some(after) = rest.strip_prefix('-') {
        rest = after;
        true
    } else if let Some(after) = rest.strip_prefix('+') {
        rest = after;
        false
    } else {
        false
    };

    let (digits, scale) = match rest.as_bytes().last().copied() {
        Some(b'k') => (&rest[..rest.len() - 1], 1024i128),
        Some(b'm') => (&rest[..rest.len() - 1], 1024i128 * 1024),
        Some(b'g') => (&rest[..rest.len() - 1], 1024i128 * 1024 * 1024),
        _ => (rest, 1i128),
    };

    let (radix, digit_text) = if let Some(hex) = digits.strip_prefix("0x") {
        if hex.is_empty()
            || !hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return false;
        }
        (16u32, hex)
    } else if digits.starts_with('0') {
        if !digits.bytes().all(|byte| matches!(byte, b'0'..=b'7')) {
            return false;
        }
        (8u32, digits)
    } else {
        match digits.as_bytes().first().copied() {
            Some(byte) if (b'1'..=b'9').contains(&byte) => {}
            _ => return false,
        }
        if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        (10u32, digits)
    };

    let mut magnitude: i128 = 0;
    for byte in digit_text.bytes() {
        let digit = match radix {
            16 => match byte {
                b'0'..=b'9' => i128::from(byte - b'0'),
                b'a'..=b'f' => i128::from(byte - b'a') + 10,
                _ => return false,
            },
            8 | 10 => i128::from(byte - b'0'),
            _ => return false,
        };
        magnitude = match magnitude
            .checked_mul(i128::from(radix))
            .and_then(|current| current.checked_add(digit))
        {
            Some(next) => next,
            None => return false,
        };
    }
    let scaled = match magnitude.checked_mul(scale) {
        Some(value) => value,
        None => return false,
    };
    let number = if negative { -scaled } else { scaled };
    number != 0 && (-2_147_483_648..=2_147_483_647).contains(&number)
}

pub fn is_bare_git_config(config_text: &str) -> bool {
    let mut in_core = false;
    let mut bare = false;
    for raw_line in git_config_lines(config_text) {
        let mut line = js_trim(&raw_line).to_string();
        if let Some(after_open) = line.strip_prefix('[')
            && let Some(close) = after_open.find(']')
        {
            let name = &after_open[..close];
            in_core = js_trim(name).to_lowercase() == "core";
            line = js_trim(&after_open[close + 1..]).to_string();
        }
        if !in_core {
            continue;
        }
        let bytes = line.as_bytes();
        if bytes.len() < 4 || !bytes[..4].eq_ignore_ascii_case(b"bare") {
            continue;
        }
        let rest = line[4..].trim_start_matches(is_js_space);
        let value = if rest.is_empty() || rest.starts_with('#') || rest.starts_with(';') {
            "true".to_string()
        } else if let Some(after_eq) = rest.strip_prefix('=') {
            parse_git_config_value(after_eq).to_lowercase()
        } else {
            continue;
        };
        bare = is_true_git_config_value(&value);
    }
    bare
}

fn parse_remote_header(line: &str) -> Option<(String, &str)> {
    let rest = line.strip_prefix('[')?;
    let rest = rest.trim_start_matches(is_js_space);
    if rest.len() < 6 || !rest.as_bytes()[..6].eq_ignore_ascii_case(b"remote") {
        return None;
    }
    let after = &rest[6..];

    let trimmed = after.trim_start_matches(is_js_space);
    if trimmed.len() < after.len()
        && let Some(name_rest) = trimmed.strip_prefix('"')
    {
        let close = name_rest.find('"')?;
        let name = &name_rest[..close];
        if name.is_empty() {
            return None;
        }
        let tail = name_rest[close + 1..].trim_start_matches(is_js_space);
        let tail = tail.strip_prefix(']')?;
        return Some((name.to_string(), tail));
    }

    if let Some(dotted) = after.strip_prefix('.') {
        let end = dotted.find(|ch: char| ch == ']' || is_js_space(ch))?;
        let name = &dotted[..end];
        if name.is_empty() {
            return None;
        }
        let tail = dotted[end..].trim_start_matches(is_js_space);
        let tail = tail.strip_prefix(']')?;
        return Some((name.to_lowercase(), tail));
    }

    None
}

pub fn parse_origin_url_from_git_config(config_text: &str) -> Option<String> {
    let mut section: Option<String> = None;
    let mut origin_url: Option<String> = None;
    let mut first_remote_url: Option<String> = None;

    for raw_line in git_config_lines(config_text) {
        let mut line = js_trim(&raw_line);
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((name, rest)) = parse_remote_header(line) {
            section = Some(name);
            line = js_trim(rest);
        } else if line.starts_with('[') {
            section = None;
            continue;
        }
        if section.is_none() {
            continue;
        }
        let bytes = line.as_bytes();
        if bytes.len() < 3 || !bytes[..3].eq_ignore_ascii_case(b"url") {
            continue;
        }
        let rest = line[3..].trim_start_matches(is_js_space);
        let Some(value_raw) = rest.strip_prefix('=') else {
            continue;
        };
        let value_raw = value_raw.trim_start_matches(is_js_space);
        let url = parse_git_config_value(value_raw);
        if url.is_empty() {
            continue;
        }
        if section.as_deref() == Some("origin") {
            if origin_url.is_none() {
                origin_url = Some(url);
            }
        } else if first_remote_url.is_none() {
            first_remote_url = Some(url);
        }
    }

    origin_url.or(first_remote_url)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn bare_git_config_cases() {
        let cases = [
            ("[core]\n\tbare = true\n", true),
            ("[core]\n\tbare = false\n", false),
            ("[core]\n\tbare\n", true),
            ("[CORE] bare = yes", true),
            ("[core]\n\tbare = 0x10 ; comment\n", true),
            ("[core]\n\tbare = 0\n", false),
            ("[core]\n\tbare = \"true\"\n", true),
            ("[core]\n\tbare = 3g\n", false),
            ("[core]\n\tbare = 1k\n", true),
            ("[core]\n\tbare = 2147483648\n", false),
            ("[core]\n\tbare = -1\n", true),
            ("[core]\n\tbare = 010\n", true),
            ("[core]\n\tbare = 08\n", false),
            ("[remote \"origin\"]\n\tbare = true\n", false),
            ("[core]\n\tbare = true\n[core]\n\tbare = false\n", false),
            ("[core]\n\tbare = tr\\\nue\n", true),
            ("[core]\n\tbare # comment\n", true),
            ("[core]\n\tbareword = true\n", false),
        ];
        for (config, expected) in cases {
            assert_eq!(is_bare_git_config(config), expected, "{config:?}");
        }
    }

    #[test]
    fn origin_url_cases() {
        let cases: [(&str, Option<&str>); 16] = [
            (
                "[remote \"origin\"]\n\turl = git@github.com:a/b.git\n",
                Some("git@github.com:a/b.git"),
            ),
            (
                "[remote \"upstream\"]\n\turl = https://x/y.git\n[remote \"origin\"]\n\turl = https://o/p.git\n",
                Some("https://o/p.git"),
            ),
            (
                "[remote \"upstream\"]\n\turl = https://x/y.git\n",
                Some("https://x/y.git"),
            ),
            (
                "[remote.Origin]\n\turl = https://legacy/x\n",
                Some("https://legacy/x"),
            ),
            (
                "[remote \"Origin\"]\n\turl = https://case/x\n",
                Some("https://case/x"),
            ),
            ("[remote \"origin\"] url = inline://x\n", Some("inline://x")),
            (
                "[remote \"origin\"]\n\turl = \"quoted # hash\" # comment\n",
                Some("quoted # hash"),
            ),
            (
                "[remote \"origin\"]\n\turl = https://a/b ; c\n",
                Some("https://a/b"),
            ),
            (
                "[remote \"origin\"]\n\turl =\n\turl = second\n",
                Some("second"),
            ),
            (
                "[remote \"origin\"]\n\turl = first\n\turl = second\n",
                Some("first"),
            ),
            ("[core]\n\turl = nope\n", None),
            (
                "[remote \"origin\"]\n\turl = https://a/\\\nb\n",
                Some("https://a/b"),
            ),
            ("[remote \"origin\"]\n\tURL = upper\n", Some("upper")),
            ("", None),
            ("# [remote \"origin\"]\n; url = x\n", None),
            (
                "[remote \"origin\"]\n\turl = a\\\"b\\\\c\n",
                Some("a\"b\\c"),
            ),
        ];
        for (config, expected) in cases {
            assert_eq!(
                parse_origin_url_from_git_config(config).as_deref(),
                expected,
                "{config:?}"
            );
        }
    }
}
