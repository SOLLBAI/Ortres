use crate::js_text::is_js_space;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedCliArgs {
    /// Flags in the order they were first set; setting a flag again replaces its value in place.
    /// `None` is TypeScript's `null` (a flag with no value).
    ///
    /// Known difference from TypeScript: a JavaScript object orders integer-like keys (`--1`)
    /// first; this `Vec` keeps insertion order for every name.
    pub flags: Vec<(String, Option<String>)>,
    pub positionals: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParseCliArgsOptions {
    pub boolean_flags: Vec<String>,
    /// Flags that always take the next token as their value, even one starting with `--`.
    pub value_flags: Vec<String>,
}

/// `tokenizeCliArgs(args)`; `None` or `""` gives no tokens.
pub fn tokenize_cli_args(args: Option<&str>) -> Vec<String> {
    let Some(input) = args else {
        return Vec::new();
    };
    if input.is_empty() {
        return Vec::new();
    }

    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut quoted = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(active_quote) = quote {
            if ch == active_quote {
                quote = None;
                quoted = true;
            } else if ch == '\\' && active_quote == '"' {
                match chars.peek().copied() {
                    Some(next) if matches!(next, '"' | '\\' | '$' | '`') => {
                        current.push(next);
                        chars.next();
                    }
                    _ => current.push(ch),
                }
            } else {
                current.push(ch);
            }
            continue;
        }

        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            quoted = true;
        } else if matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0C' | '\x0B') {
            if !current.is_empty() || quoted {
                tokens.push(std::mem::take(&mut current));
                quoted = false;
            }
        } else if ch == '\\' {
            match chars.peek().copied() {
                Some(next) if is_js_space(next) || next == '\'' || next == '"' => {
                    current.push(next);
                    chars.next();
                }
                _ => current.push(ch),
            }
        } else {
            current.push(ch);
        }
    }

    if !current.is_empty() || quoted {
        tokens.push(current);
    }
    tokens
}

fn set_flag(flags: &mut Vec<(String, Option<String>)>, name: String, value: Option<String>) {
    if let Some(entry) = flags.iter_mut().find(|(existing, _)| existing == &name) {
        entry.1 = value;
    } else {
        flags.push((name, value));
    }
}

/// `parseCliArgs(tokenizeCliArgs(args), options)`.
pub fn parse_cli_args_str(args: &str, options: &ParseCliArgsOptions) -> ParsedCliArgs {
    parse_cli_args(&tokenize_cli_args(Some(args)), options)
}

/// `parseCliArgs(tokens, options)` for an already split list.
///
/// Known difference from TypeScript: a JavaScript object orders integer-like keys (`--1`)
/// first; this `Vec` keeps insertion order for every name.
pub fn parse_cli_args(tokens: &[String], options: &ParseCliArgsOptions) -> ParsedCliArgs {
    let mut flags: Vec<(String, Option<String>)> = Vec::new();
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0;

    while index < tokens.len() {
        let token = &tokens[index];

        if token == "--" {
            positionals.extend(tokens[index + 1..].iter().cloned());
            break;
        }

        if let Some(rest) = token.strip_prefix("--") {
            if let Some((name, value)) = rest.split_once('=') {
                set_flag(&mut flags, name.to_owned(), Some(value.to_owned()));
                index += 1;
                continue;
            }

            if options.boolean_flags.iter().any(|flag| flag == rest) {
                set_flag(&mut flags, rest.to_owned(), None);
                index += 1;
                continue;
            }

            let next = tokens.get(index + 1);
            if let Some(next) = next
                && (options.value_flags.iter().any(|flag| flag == rest) || !next.starts_with("--"))
            {
                set_flag(&mut flags, rest.to_owned(), Some(next.clone()));
                index += 2;
            } else {
                set_flag(&mut flags, rest.to_owned(), None);
                index += 1;
            }
        } else {
            positionals.push(token.clone());
            index += 1;
        }
    }

    ParsedCliArgs { flags, positionals }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    fn flag(name: &str, value: Option<&str>) -> (String, Option<String>) {
        (name.to_string(), value.map(str::to_string))
    }

    #[test]
    fn tokenize_empty() {
        assert_eq!(tokenize_cli_args(None), Vec::<String>::new());
        assert_eq!(tokenize_cli_args(Some("")), Vec::<String>::new());
    }

    #[test]
    fn tokenize_cases() {
        assert_eq!(tokenize_cli_args(Some("a b  c")), strings(&["a", "b", "c"]));
        assert_eq!(
            tokenize_cli_args(Some("--model gpt-5 --fast")),
            strings(&["--model", "gpt-5", "--fast"])
        );
        assert_eq!(
            tokenize_cli_args(Some("'a b' \"c \\\" d\" e\\ f")),
            strings(&["a b", "c \" d", "e f"])
        );
        assert_eq!(tokenize_cli_args(Some("\"\" ''")), strings(&["", ""]));
        assert_eq!(tokenize_cli_args(Some("a\\nb")), strings(&["a\\nb"]));
        assert_eq!(
            tokenize_cli_args(Some("--x=1 -- --y z")),
            strings(&["--x=1", "--", "--y", "z"])
        );
        assert_eq!(
            tokenize_cli_args(Some("\"a\\$b\\c\"")),
            strings(&["a$b\\c"])
        );
        assert_eq!(tokenize_cli_args(Some("x\t\ny")), strings(&["x", "y"]));
        assert_eq!(
            tokenize_cli_args(Some("'unterminated")),
            strings(&["unterminated"])
        );
    }

    #[test]
    fn parse_mixed_flags_and_positionals_after_stop() {
        assert_eq!(
            parse_cli_args_str(
                "--model gpt-5 --fast --effort=high file.ts -- --raw x",
                &ParseCliArgsOptions::default()
            ),
            ParsedCliArgs {
                flags: vec![
                    flag("model", Some("gpt-5")),
                    flag("fast", None),
                    flag("effort", Some("high")),
                ],
                positionals: strings(&["file.ts", "--raw", "x"]),
            }
        );
    }

    #[test]
    fn boolean_flag_does_not_consume_next_token() {
        let options = ParseCliArgsOptions {
            boolean_flags: strings(&["fast"]),
            ..ParseCliArgsOptions::default()
        };
        assert_eq!(
            parse_cli_args_str("--fast file.ts", &options),
            ParsedCliArgs {
                flags: vec![flag("fast", None)],
                positionals: strings(&["file.ts"]),
            }
        );
    }

    #[test]
    fn value_flag_consumes_next_flag_like_token() {
        let options = ParseCliArgsOptions {
            value_flags: strings(&["prompt"]),
            ..ParseCliArgsOptions::default()
        };
        assert_eq!(
            parse_cli_args(&strings(&["--prompt", "--literal", "--x", "--y"]), &options),
            ParsedCliArgs {
                flags: vec![
                    flag("prompt", Some("--literal")),
                    flag("x", None),
                    flag("y", None),
                ],
                positionals: Vec::new(),
            }
        );
    }

    #[test]
    fn repeated_flag_replaces_in_place() {
        assert_eq!(
            parse_cli_args_str("--a 1 --a 2 --b", &ParseCliArgsOptions::default()),
            ParsedCliArgs {
                flags: vec![flag("a", Some("2")), flag("b", None)],
                positionals: Vec::new(),
            }
        );
    }

    #[test]
    fn equals_form_allows_empty_name_and_value() {
        assert_eq!(
            parse_cli_args_str("--=v --k=", &ParseCliArgsOptions::default()),
            ParsedCliArgs {
                flags: vec![flag("", Some("v")), flag("k", Some(""))],
                positionals: Vec::new(),
            }
        );
    }
}
