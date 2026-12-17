fn is_separator(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{c}' | '\u{b}')
}

pub(crate) fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// `tokenizeCliArgs`. `None` or `""` → empty.
pub fn tokenize_cli_args(args: Option<&str>) -> Vec<String> {
    let Some(input) = args else {
        return Vec::new();
    };
    if input.is_empty() {
        return Vec::new();
    }

    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut quoted = false;
    let mut index = 0usize;

    while index < chars.len() {
        let ch = chars[index];
        if let Some(active_quote) = quote {
            if ch == active_quote {
                quote = None;
                quoted = true;
            } else if ch == '\\' && active_quote == '"' {
                let next = chars.get(index + 1).copied();
                if next.is_some_and(|value| matches!(value, '"' | '\\' | '$' | '`')) {
                    if let Some(value) = next {
                        current.push(value);
                    }
                    index += 1;
                } else {
                    current.push(ch);
                }
            } else {
                current.push(ch);
            }
            index += 1;
            continue;
        }

        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            quoted = true;
        } else if is_separator(ch) {
            if !current.is_empty() || quoted {
                tokens.push(std::mem::take(&mut current));
                quoted = false;
            }
        } else if ch == '\\' {
            let next = chars.get(index + 1).copied();
            if next.is_some_and(|value| is_js_space(value) || value == '\'' || value == '"') {
                if let Some(value) = next {
                    current.push(value);
                }
                index += 1;
            } else {
                current.push(ch);
            }
        } else {
            current.push(ch);
        }
        index += 1;
    }

    if !current.is_empty() || quoted {
        tokens.push(current);
    }
    tokens
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn tokenizes_like_node() {
        let cases: &[(Option<&str>, &[&str])] = &[
            (
                Some(r#"--config model=\"gpt-6.1-sol\" --strict-config"#),
                &["--config", r#"model="gpt-6.1-sol""#, "--strict-config"],
            ),
            (
                Some(r#"--append-system-prompt don\'t --verbose"#),
                &["--append-system-prompt", "don't", "--verbose"],
            ),
            (
                Some(r#"--config model="gpt 5" --enable foo\ bar --config=profile='work profile'"#),
                &[
                    "--config",
                    "model=gpt 5",
                    "--enable",
                    "foo bar",
                    "--config=profile=work profile",
                ],
            ),
            (
                Some("--add-dir /tmp/project\\ "),
                &["--add-dir", "/tmp/project "],
            ),
            (
                Some("--add-dir /tmp/project\\\t --verbose"),
                &["--add-dir", "/tmp/project\t", "--verbose"],
            ),
            (
                Some("--add-dir /tmp/project\u{a0}name --verbose"),
                &["--add-dir", "/tmp/project\u{a0}name", "--verbose"],
            ),
            (
                Some("--add-dir /tmp/project\u{2028}name --verbose"),
                &["--add-dir", "/tmp/project\u{2028}name", "--verbose"],
            ),
            (Some(" \t\n"), &[]),
            (
                Some(" \t--add-dir /tmp/project \t\n"),
                &["--add-dir", "/tmp/project"],
            ),
            (
                Some(r#"--config cacheDir=C:\Users\me --config "quoted=C:\Users\me""#),
                &[
                    "--config",
                    r"cacheDir=C:\Users\me",
                    "--config",
                    r"quoted=C:\Users\me",
                ],
            ),
            (Some(r#"a "" '' b"#), &["a", "", "", "b"]),
            (
                Some(r#""a\$b\`c\\d\e" x\u00a0"#),
                &["a$b`c\\d\\e", r"x\u00a0"],
            ),
            (Some(r#""unterminated x"#), &["unterminated x"]),
            (Some("a\\\u{a0}b"), &["a\u{a0}b"]),
            (Some("a\\"), &["a\\"]),
            (Some("'it''s'"), &["its"]),
            (Some("a\u{b}b\u{c}c\rd"), &["a", "b", "c", "d"]),
            (None, &[]),
        ];

        for (input, expected) in cases {
            assert_eq!(
                tokenize_cli_args(*input),
                expected
                    .iter()
                    .map(|value| (*value).to_owned())
                    .collect::<Vec<_>>(),
                "input={input:?}"
            );
        }
    }
}
