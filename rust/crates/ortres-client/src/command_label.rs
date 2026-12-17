pub const SHELL_OPTIONS_WITH_VALUE: &[&str] = &["-o", "-O", "--rcfile", "--init-file"];

/// JavaScript's `\s` (and the set `String.prototype.trim` removes).
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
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

pub fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

pub fn js_trim_start(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

pub fn js_trim_end(text: &str) -> &str {
    text.trim_end_matches(is_js_space)
}

fn slice_chars(chars: &[char], start: usize, end: usize) -> String {
    if start >= end {
        return String::new();
    }
    let clamped_end = end.min(chars.len());
    chars
        .get(start..clamped_end)
        .map(|slice| slice.iter().collect())
        .unwrap_or_default()
}

fn is_windows_path(current: &str) -> bool {
    let mut chars = current.chars();
    let prefix_len = match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {
            if chars.next() != Some(':') {
                return false;
            }
            2
        }
        Some('.') => {
            if chars.next() == Some('.') {
                2
            } else {
                1
            }
        }
        _ => return false,
    };
    let rest = current.get(prefix_len..).unwrap_or("");
    if rest.is_empty() {
        return true;
    }
    let Some(after_backslash) = rest.strip_prefix('\\') else {
        return false;
    };
    !after_backslash.chars().any(is_js_space)
}

/// `tokenizeShellCommand`. `None` when a quote, escape, backtick, `$(`/`(` or `${` is left open.
pub fn tokenize_shell_command(command: &str) -> Option<Vec<String>> {
    let input: Vec<char> = js_trim(command).chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaping = false;
    let mut in_backticks = false;
    let mut substitution_depth = 0usize;
    let mut parameter_expansion_depth = 0usize;
    let mut token_started = false;
    let mut index = 0usize;

    while index < input.len() {
        let character = input[index];
        if escaping {
            current.push(character);
            escaping = false;
            token_started = true;
            index += 1;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            let next_character = input.get(index + 1).copied();
            let windows_path = quote.is_none() && is_windows_path(&current);
            if (quote == Some('"') || windows_path)
                && next_character.is_some_and(|next| {
                    next != '"' && next != '\\' && next != '$' && next != '`' && next != '\n'
                })
            {
                current.push(character);
                token_started = true;
                index += 1;
                continue;
            }
            escaping = true;
            token_started = true;
            index += 1;
            continue;
        }
        if in_backticks {
            current.push(character);
            if character == '`' {
                in_backticks = false;
            }
            token_started = true;
            index += 1;
            continue;
        }
        if let Some(active_quote) = quote {
            if character == active_quote {
                quote = None;
            } else {
                current.push(character);
            }
            token_started = true;
            index += 1;
            continue;
        }
        if character == '`' {
            current.push(character);
            in_backticks = true;
            token_started = true;
            index += 1;
            continue;
        }
        if character == '$' && input.get(index + 1) == Some(&'{') {
            current.push('$');
            current.push('{');
            parameter_expansion_depth += 1;
            token_started = true;
            index += 2;
            continue;
        }
        if character == '{' && parameter_expansion_depth > 0 {
            current.push(character);
            parameter_expansion_depth += 1;
            token_started = true;
            index += 1;
            continue;
        }
        if character == '}' && parameter_expansion_depth > 0 {
            current.push(character);
            parameter_expansion_depth -= 1;
            token_started = true;
            index += 1;
            continue;
        }
        if character == '$' && input.get(index + 1) == Some(&'(') {
            current.push('$');
            current.push('(');
            substitution_depth += 1;
            token_started = true;
            index += 2;
            continue;
        }
        if character == '(' {
            current.push(character);
            substitution_depth += 1;
            token_started = true;
            index += 1;
            continue;
        }
        if character == ')' && substitution_depth > 0 {
            current.push(character);
            substitution_depth -= 1;
            token_started = true;
            index += 1;
            continue;
        }
        if character == '"' || character == '\'' {
            quote = Some(character);
            token_started = true;
            index += 1;
            continue;
        }
        if is_js_space(character) {
            if substitution_depth > 0 || parameter_expansion_depth > 0 {
                current.push(character);
                token_started = true;
                index += 1;
                continue;
            }
            if token_started {
                tokens.push(std::mem::take(&mut current));
                token_started = false;
            }
            index += 1;
            continue;
        }
        current.push(character);
        token_started = true;
        index += 1;
    }

    if quote.is_some()
        || escaping
        || in_backticks
        || substitution_depth > 0
        || parameter_expansion_depth > 0
    {
        return None;
    }
    if token_started {
        tokens.push(current);
    }
    Some(tokens)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommandSplit {
    pub first_command: String,
    pub remaining_command: Option<String>,
    pub separator: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Heredoc {
    delimiter: String,
    strip_tabs: bool,
}

#[derive(Debug, Clone, Copy)]
struct ShellSeparator {
    index: usize,
    length: usize,
}

#[derive(Debug, Clone, Copy)]
struct ShellCommentRange {
    start: usize,
    end: usize,
}

fn command_without_shell_comments(
    command: &[char],
    end: usize,
    comments: &[ShellCommentRange],
) -> String {
    let mut result = String::new();
    let mut cursor = 0usize;
    for comment in comments {
        if comment.start >= end {
            break;
        }
        result.push_str(&slice_chars(command, cursor, comment.start));
        cursor = comment.end.min(end);
    }
    result.push_str(&slice_chars(command, cursor, end));
    result
}

fn read_heredoc_delimiter(
    command: &[char],
    start: usize,
    strip_tabs: bool,
) -> Option<(Heredoc, usize)> {
    let mut index = start;
    while matches!(command.get(index), Some(' ') | Some('\t')) {
        index += 1;
    }

    let mut delimiter = String::new();
    let mut quote: Option<char> = None;
    let mut escaping = false;
    while index < command.len() {
        let character = command[index];
        if escaping {
            delimiter.push(character);
            escaping = false;
            index += 1;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            escaping = true;
            index += 1;
            continue;
        }
        if let Some(active_quote) = quote {
            if character == active_quote {
                quote = None;
            } else {
                delimiter.push(character);
            }
            index += 1;
            continue;
        }
        if character == '"' || character == '\'' {
            quote = Some(character);
            index += 1;
            continue;
        }
        if is_js_space(character) || matches!(character, ';' | '&' | '|' | '<' | '>' | '(' | ')') {
            break;
        }
        delimiter.push(character);
        index += 1;
    }

    if delimiter.is_empty() || quote.is_some() || escaping {
        return None;
    }
    Some((
        Heredoc {
            delimiter,
            strip_tabs,
        },
        index,
    ))
}

fn command_after_heredocs(command: &[char], start: usize, heredocs: &[Heredoc]) -> Option<String> {
    let mut cursor = start;
    for heredoc in heredocs {
        let mut found_delimiter = false;
        while cursor <= command.len() {
            let newline_index = (cursor..command.len()).find(|&at| command[at] == '\n');
            let line_end = newline_index.unwrap_or(command.len());
            let raw_line = slice_chars(command, cursor, line_end);
            let line = raw_line.strip_suffix('\r').unwrap_or(&raw_line);
            let comparable_line = if heredoc.strip_tabs {
                line.trim_start_matches('\t')
            } else {
                line
            };
            cursor = newline_index.map_or(command.len(), |at| at + 1);
            if comparable_line == heredoc.delimiter {
                found_delimiter = true;
                break;
            }
            if newline_index.is_none() {
                break;
            }
        }
        if !found_delimiter {
            return None;
        }
    }

    let remaining = slice_chars(command, cursor, command.len());
    let trimmed = js_trim(&remaining);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// `splitFirstShellCommand`.
pub fn split_first_shell_command(command: &str) -> ShellCommandSplit {
    let chars: Vec<char> = command.chars().collect();
    let len = chars.len();
    let mut quote: Option<char> = None;
    let mut power_shell_here_string_quote: Option<char> = None;
    let mut escaping = false;
    let mut in_backticks = false;
    let mut in_comment = false;
    let mut substitution_depth = 0usize;
    let mut parameter_expansion_depth = 0usize;
    let mut heredocs: Vec<Heredoc> = Vec::new();
    let mut comments: Vec<ShellCommentRange> = Vec::new();
    let mut comment_start = 0usize;
    let mut separator_before_heredocs: Option<ShellSeparator> = None;
    let mut index = 0usize;

    loop {
        if index >= len {
            break;
        }
        let character = chars[index];

        if let Some(here_quote) = power_shell_here_string_quote {
            if character == here_quote
                && chars.get(index + 1) == Some(&'@')
                && (index == 0 || chars.get(index - 1) == Some(&'\n'))
            {
                power_shell_here_string_quote = None;
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if in_comment {
            if character != '\n' {
                index += 1;
                continue;
            }
            in_comment = false;
            comments.push(ShellCommentRange {
                start: comment_start,
                end: index,
            });
        }
        if escaping {
            escaping = false;
            index += 1;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            escaping = true;
            index += 1;
            continue;
        }
        if in_backticks {
            if character == '`' {
                in_backticks = false;
            }
            index += 1;
            continue;
        }
        if let Some(active_quote) = quote {
            if character == active_quote {
                quote = None;
            }
            index += 1;
            continue;
        }
        if character == '@'
            && matches!(chars.get(index + 1), Some('"') | Some('\''))
            && (chars.get(index + 2) == Some(&'\n')
                || (chars.get(index + 2) == Some(&'\r') && chars.get(index + 3) == Some(&'\n')))
        {
            power_shell_here_string_quote = chars.get(index + 1).copied();
            index += 2;
            continue;
        }
        if character == '"' || character == '\'' {
            quote = Some(character);
            index += 1;
            continue;
        }
        if character == '`' {
            in_backticks = true;
            index += 1;
            continue;
        }
        let previous = if index == 0 {
            None
        } else {
            chars.get(index - 1).copied()
        };
        if character == '#'
            && (index == 0
                || previous.is_some_and(|value| {
                    is_js_space(value) || matches!(value, ';' | '&' | '|' | '(')
                }))
        {
            in_comment = true;
            comment_start = index;
            index += 1;
            continue;
        }
        if character == '$' && chars.get(index + 1) == Some(&'{') {
            parameter_expansion_depth += 1;
            index += 2;
            continue;
        }
        if character == '{' && parameter_expansion_depth > 0 {
            parameter_expansion_depth += 1;
            index += 1;
            continue;
        }
        if character == '}' && parameter_expansion_depth > 0 {
            parameter_expansion_depth -= 1;
            index += 1;
            continue;
        }
        if character == '(' {
            substitution_depth += 1;
            index += 1;
            continue;
        }
        if character == ')' && substitution_depth > 0 {
            substitution_depth -= 1;
            index += 1;
            continue;
        }
        if substitution_depth > 0 || parameter_expansion_depth > 0 {
            index += 1;
            continue;
        }

        if character == '<'
            && chars.get(index + 1) == Some(&'<')
            && chars.get(index + 2) != Some(&'<')
        {
            let strip_tabs = chars.get(index + 2) == Some(&'-');
            let delimiter_start = index + if strip_tabs { 3 } else { 2 };
            let Some((heredoc, end)) = read_heredoc_delimiter(&chars, delimiter_start, strip_tabs)
            else {
                return ShellCommandSplit {
                    first_command: js_trim(command).to_owned(),
                    remaining_command: None,
                    separator: None,
                };
            };
            heredocs.push(heredoc);
            index = end;
            continue;
        }

        let is_double_operator = (character == '&' && chars.get(index + 1) == Some(&'&'))
            || (character == '|'
                && (chars.get(index + 1) == Some(&'|') || chars.get(index + 1) == Some(&'&')));
        let is_redirection_ampersand = character == '&'
            && (previous == Some('>')
                || previous == Some('<')
                || chars.get(index + 1) == Some(&'>'));
        if (!is_double_operator && !matches!(character, ';' | '&' | '|' | '\n'))
            || is_redirection_ampersand
        {
            index += 1;
            continue;
        }

        if character == '\n' && !heredocs.is_empty() {
            let separator = separator_before_heredocs;
            let first_end = separator.map_or(index, |value| value.index);
            let raw_first = command_without_shell_comments(&chars, first_end, &comments);
            let first_command = js_trim_start(&raw_first).to_owned();
            let command_before_heredocs = separator
                .map(|value| {
                    let before = slice_chars(&chars, value.index + value.length, index);
                    js_trim(&before).to_owned()
                })
                .unwrap_or_default();
            let command_following_heredocs = command_after_heredocs(&chars, index + 1, &heredocs);
            let mut parts: Vec<String> = Vec::new();
            if !command_before_heredocs.is_empty() {
                parts.push(command_before_heredocs);
            }
            if let Some(following) = command_following_heredocs
                && !following.is_empty()
            {
                parts.push(following);
            }
            let remaining_command = parts.join("\n");
            return ShellCommandSplit {
                first_command,
                remaining_command: if remaining_command.is_empty() {
                    None
                } else {
                    Some(remaining_command)
                },
                separator: Some(separator.map_or_else(
                    || "\n".to_owned(),
                    |value| slice_chars(&chars, value.index, value.index + value.length),
                )),
            };
        }
        if !heredocs.is_empty() {
            if separator_before_heredocs.is_none() {
                separator_before_heredocs = Some(ShellSeparator {
                    index,
                    length: if is_double_operator { 2 } else { 1 },
                });
            }
            index += if is_double_operator { 2 } else { 1 };
            continue;
        }

        let raw_first = command_without_shell_comments(&chars, index, &comments);
        let first_command = js_trim_start(&raw_first).to_owned();
        let mut next_command_index = index + if is_double_operator { 2 } else { 1 };
        while let Some(&next_char) = chars.get(next_command_index) {
            if !is_js_space(next_char) {
                break;
            }
            next_command_index += 1;
        }
        let next_command_raw = slice_chars(&chars, next_command_index, len);
        let next_command = js_trim(&next_command_raw).to_owned();
        return ShellCommandSplit {
            first_command,
            remaining_command: if next_command.is_empty() {
                None
            } else {
                Some(next_command)
            },
            separator: Some(if is_double_operator {
                slice_chars(&chars, index, index + 2)
            } else {
                character.to_string()
            }),
        };
    }

    if in_comment {
        comments.push(ShellCommentRange {
            start: comment_start,
            end: len,
        });
    }
    let raw_first = command_without_shell_comments(&chars, len, &comments);
    ShellCommandSplit {
        first_command: js_trim(&raw_first).to_owned(),
        remaining_command: None,
        separator: None,
    }
}

/// `commandWithoutLeadingShellComments`.
pub fn command_without_leading_shell_comments(command: &str) -> Option<String> {
    let mut remaining = js_trim_start(command);
    while remaining.starts_with('#') {
        let newline_index = remaining.find('\n')?;
        remaining = js_trim_start(remaining.get(newline_index + 1..).unwrap_or(""));
    }
    if remaining.is_empty() {
        None
    } else {
        Some(remaining.to_owned())
    }
}

/// `withoutShellLineContinuations`.
pub fn without_shell_line_continuations(command: &str) -> String {
    let chars: Vec<char> = command.chars().collect();
    let mut normalized = String::new();
    let mut quote: Option<char> = None;
    let mut escaping = false;
    let mut index = 0usize;
    while index < chars.len() {
        let character = chars[index];
        if escaping {
            normalized.push(character);
            escaping = false;
            index += 1;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            if chars.get(index + 1) == Some(&'\n') {
                index += 2;
                continue;
            }
            if chars.get(index + 1) == Some(&'\r') && chars.get(index + 2) == Some(&'\n') {
                index += 3;
                continue;
            }
            normalized.push(character);
            escaping = true;
            index += 1;
            continue;
        }
        if let Some(active_quote) = quote {
            if character == active_quote {
                quote = None;
            }
        } else if character == '"' || character == '\'' {
            quote = Some(character);
        }
        normalized.push(character);
        index += 1;
    }
    normalized
}

const REDIRECTION_OPERATORS: [&str; 10] =
    ["<<<", "<<-", "<<", "<>", ">>", ">|", "<&", ">&", "<", ">"];

fn redirection_prefix_len(token: &str) -> Option<usize> {
    let bytes = token.as_bytes();
    let first = *bytes.first()?;
    if first.is_ascii_digit() {
        return Some(
            bytes
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count(),
        );
    }
    if first == b'*' {
        return Some(1);
    }
    if first == b'{' {
        let rest = token.get(1..)?;
        let rest_bytes = rest.as_bytes();
        let first_name = *rest_bytes.first()?;
        if !(first_name.is_ascii_alphabetic() || first_name == b'_') {
            return None;
        }
        let mut name_len = 1usize;
        for &byte in rest_bytes.iter().skip(1) {
            if byte.is_ascii_alphanumeric() || byte == b'_' {
                name_len += 1;
            } else {
                break;
            }
        }
        if rest_bytes.get(name_len) != Some(&b'}') {
            return None;
        }
        return Some(1 + name_len + 1);
    }
    None
}

fn match_redirection_operator(token: &str, at: usize) -> Option<&str> {
    let rest = token.get(at..)?;
    for operator in REDIRECTION_OPERATORS {
        if let Some(after) = rest.strip_prefix(operator) {
            return Some(after);
        }
    }
    None
}

fn valid_redirection_rest(rest: &str) -> Option<&str> {
    if rest
        .chars()
        .any(|value| matches!(value, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
    {
        None
    } else {
        Some(rest)
    }
}

fn redirection_rest(token: &str) -> Option<&str> {
    if let Some(rest) = token.strip_prefix("&>>") {
        return valid_redirection_rest(rest);
    }
    if let Some(rest) = token.strip_prefix("&>") {
        return valid_redirection_rest(rest);
    }
    if let Some(prefix_len) = redirection_prefix_len(token)
        && let Some(after) = match_redirection_operator(token, prefix_len)
    {
        return valid_redirection_rest(after);
    }
    let after = match_redirection_operator(token, 0)?;
    valid_redirection_rest(after)
}

/// `indexAfterShellRedirection`. Note it can return `tokens.len() + 1` (a redirection with no target).
pub fn index_after_shell_redirection(tokens: &[String], index: usize) -> Option<usize> {
    let token = tokens.get(index)?;
    if token.is_empty() || token.starts_with("<(") || token.starts_with(">(") {
        return None;
    }
    let rest = redirection_rest(token)?;
    if !rest.is_empty() {
        return Some(index + 1);
    }
    if tokens.get(index + 1).is_none() {
        Some(tokens.len() + 1)
    } else {
        Some(index + 2)
    }
}

/// `serializeShellTokens`: each token in single quotes, `'` written as `'\''`, joined by one space.
pub fn serialize_shell_tokens(tokens: &[String]) -> String {
    tokens
        .iter()
        .map(|token| format!("'{}'", token.replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_short_command_option(option: &str) -> bool {
    let Some(rest) = option.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_alphabetic()) && rest.contains('c')
}

/// `shellCommandArgumentIndex`.
pub fn shell_command_argument_index(tokens: &[String], start: usize) -> Option<usize> {
    let mut index = start;
    while index < tokens.len() {
        let Some(option) = tokens.get(index) else {
            break;
        };
        if option == "--" || !option.starts_with('-') {
            return None;
        }
        if SHELL_OPTIONS_WITH_VALUE.contains(&option.as_str()) {
            index += 2;
            continue;
        }
        if option == "--command" || is_short_command_option(option) {
            return Some(index + 1);
        }
        index += 1;
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn toks(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn tokenizes_shell_commands() {
        let cases: &[(&str, Option<&[&str]>)] = &[
            ("git status", Some(&["git", "status"])),
            ("  echo   'a b'  \"c d\" ", Some(&["echo", "a b", "c d"])),
            ("echo \"a\\\"b\"", Some(&["echo", "a\"b"])),
            ("echo a\\ b", Some(&["echo", "a b"])),
            ("echo 'unterminated", None),
            (
                "echo $(git rev-parse HEAD) done",
                Some(&["echo", "$(git rev-parse HEAD)", "done"]),
            ),
            ("echo ${HOME:-a b} x", Some(&["echo", "${HOME:-a b}", "x"])),
            (
                "cd C:\\Users\\me && x",
                Some(&["cd", "C:\\Users\\me", "&&", "x"]),
            ),
            ("echo `date` x", Some(&["echo", "`date`", "x"])),
            ("echo a\\", None),
            ("echo \"C:\\path\"", Some(&["echo", "C:\\path"])),
            ("a ( b c ) d", Some(&["a", "( b c )", "d"])),
            ("''", Some(&[""])),
            ("x \"\" y", Some(&["x", "", "y"])),
            ("é ü", Some(&["é", "ü"])),
        ];
        for (input, expected) in cases {
            let expected = expected.map(toks);
            assert_eq!(tokenize_shell_command(input), expected, "input={input:?}");
        }
    }

    #[test]
    fn splits_first_shell_command() {
        let cases: &[(&str, &str, Option<&str>, Option<&str>)] = &[
            (
                "vp test && git status",
                "vp test ",
                Some("git status"),
                Some("&&"),
            ),
            ("a; b", "a", Some("b"), Some(";")),
            ("a | b", "a ", Some("b"), Some("|")),
            ("a || b", "a ", Some("b"), Some("||")),
            ("a |& b", "a ", Some("b"), Some("|&")),
            ("a & b", "a ", Some("b"), Some("&")),
            ("a > out 2>&1 && b", "a > out 2>&1 ", Some("b"), Some("&&")),
            ("a &> f; b", "a &> f", Some("b"), Some(";")),
            (
                "cd /tmp && # use the selected workspace\nnpm test",
                "cd /tmp ",
                Some("# use the selected workspace\nnpm test"),
                Some("&&"),
            ),
            ("# only comment", "", None, None),
            ("echo 'x;y' ; z", "echo 'x;y' ", Some("z"), Some(";")),
            ("echo $(a; b); c", "echo $(a; b)", Some("c"), Some(";")),
            (
                "cd /tmp <<-EOF\n\tnot-a-command\n\tEOF\nbun test",
                "cd /tmp <<-EOF",
                Some("bun test"),
                Some("\n"),
            ),
            (
                "cd /tmp <<A <<B\none\nA\ntwo\nB\ngit status",
                "cd /tmp <<A <<B",
                Some("git status"),
                Some("\n"),
            ),
            (
                "cd /tmp <<EOF && pnpm test\nnot-a-command\nEOF\nbun test",
                "cd /tmp <<EOF ",
                Some("pnpm test\nbun test"),
                Some("&&"),
            ),
            ("cat <<'EOF'\nbody\nEOF", "cat <<'EOF'", None, Some("\n")),
            ("cat << \nx", "cat << \nx", None, None),
            ("a <<< here; b", "a <<< here; b", None, None),
            ("@\"\nx;y\n\"@; z", "@\"\nx;y\n\"@", Some("z"), Some(";")),
            ("a\nb", "a", Some("b"), Some("\n")),
            ("a #c;d\nb", "a ", Some("b"), Some("\n")),
            ("echo a#b; c", "echo a#b", Some("c"), Some(";")),
            ("  x  ;  ", "x  ", None, Some(";")),
            ("a ${x;y} ; b", "a ${x;y} ", Some("b"), Some(";")),
            ("echo `a;b`; c", "echo `a;b`", Some("c"), Some(";")),
        ];
        for (input, first, remaining, separator) in cases {
            assert_eq!(
                split_first_shell_command(input),
                ShellCommandSplit {
                    first_command: (*first).to_owned(),
                    remaining_command: remaining.map(|value| value.to_owned()),
                    separator: separator.map(|value| value.to_owned()),
                },
                "input={input:?}"
            );
        }
    }

    #[test]
    fn strips_leading_shell_comments() {
        assert_eq!(
            command_without_leading_shell_comments("# a\n  # b\ngit status"),
            Some("git status".to_owned())
        );
        assert_eq!(command_without_leading_shell_comments("# only"), None);
        assert_eq!(
            command_without_leading_shell_comments("  x"),
            Some("x".to_owned())
        );
        assert_eq!(command_without_leading_shell_comments("   "), None);
        assert_eq!(command_without_leading_shell_comments("#a\n"), None);
    }

    #[test]
    fn removes_shell_line_continuations() {
        assert_eq!(without_shell_line_continuations("a \\\nb"), "a b");
        assert_eq!(without_shell_line_continuations("a \\\r\nb"), "a b");
        assert_eq!(without_shell_line_continuations("'a \\\nb'"), "'a \\\nb'");
        assert_eq!(without_shell_line_continuations("\"a \\\nb\""), "\"a b\"");
        assert_eq!(without_shell_line_continuations("a\\\\\nb"), "a\\\\\nb");
        assert_eq!(without_shell_line_continuations("a \\x"), "a \\x");
    }

    #[test]
    fn finds_the_index_after_a_shell_redirection() {
        let cases: &[(&[&str], Option<usize>)] = &[
            (&[">/tmp/log", "npm"], Some(1)),
            (&["2>&", "1", "node"], Some(2)),
            (&["{output}>/tmp/log", "deno"], Some(1)),
            (&["<(rg", "x)"], None),
            (&[">"], Some(2)),
            (&["2>", "f", "x"], Some(2)),
            (&["&>>f", "x"], Some(1)),
            (&["*>x"], Some(1)),
            (&["x"], None),
        ];
        for (tokens, expected) in cases {
            assert_eq!(
                index_after_shell_redirection(&toks(tokens), 0),
                *expected,
                "tokens={tokens:?}"
            );
        }
    }

    #[test]
    fn serializes_shell_tokens_with_single_quotes() {
        assert_eq!(serialize_shell_tokens(&toks(&["a"])), "'a'");
        assert_eq!(
            serialize_shell_tokens(&toks(&["it's", "b c"])),
            "'it'\\''s' 'b c'"
        );
        assert_eq!(serialize_shell_tokens(&[]), "");
    }

    #[test]
    fn finds_the_shell_command_argument_index() {
        let cases: &[(&[&str], Option<usize>)] = &[
            (&["bash", "-lc", "git"], Some(2)),
            (&["bash", "--rcfile", "/x", "-c", "s"], Some(4)),
            (&["bash", "-o", "x", "--command", "s"], Some(4)),
            (&["bash", "--", "-c"], None),
            (&["bash", "script.sh"], None),
            (&["bash", "-l"], None),
            (&["bash", "-xec", "s"], Some(2)),
            (&["bash", "-c1"], None),
        ];
        for (tokens, expected) in cases {
            assert_eq!(
                shell_command_argument_index(&toks(tokens), 1),
                *expected,
                "tokens={tokens:?}"
            );
        }
    }

    #[test]
    fn uses_javascript_whitespace() {
        assert!(is_js_space('\u{feff}'));
        assert!(is_js_space('\u{a0}'));
        assert!(is_js_space('\u{2028}'));
        assert!(!is_js_space('\u{85}'));
        assert!(!is_js_space('x'));
        assert_eq!(js_trim("\u{feff} a \u{85}"), "a \u{85}");
    }
}
