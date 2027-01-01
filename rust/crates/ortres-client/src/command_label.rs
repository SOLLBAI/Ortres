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

const MAX_COMMAND_SEGMENTS: i64 = 64;

const SHELL_PROGRAMS: &[&str] = &["sh", "bash", "zsh", "dash", "ash", "ksh", "fish"];
const WINDOWS_SHELL_PROGRAMS: &[&str] = &[
    "cmd",
    "cmd.exe",
    "powershell",
    "powershell.exe",
    "pwsh",
    "pwsh.exe",
];
const SHELL_COMMAND_WRAPPERS: &[&str] = &["builtin", "command", "exec"];
const SHELL_PRECOMMAND_MODIFIERS: &[&str] = &["nocorrect", "noglob", "time"];
const POWERSHELL_SETUP_PROGRAMS: &[&str] = &["pop-location", "push-location", "set-location"];
const POWERSHELL_FLAGS: &[&str] = &["-mta", "-nologo", "-noninteractive", "-noprofile", "-sta"];
const POWERSHELL_OPTIONS_WITH_VALUE: &[&str] = &[
    "-configurationname",
    "-executionpolicy",
    "-inputformat",
    "-outputformat",
    "-version",
    "-windowstyle",
    "-workingdirectory",
];
const START_PROCESS_FLAGS: &[&str] = &[
    "-confirm",
    "-debug",
    "-loaduserprofile",
    "-nonewwindow",
    "-passthru",
    "-usenewenvironment",
    "-verbose",
    "-wait",
    "-whatif",
];
const START_PROCESS_OPTIONS_WITH_VALUE: &[&str] = &[
    "-argumentlist",
    "-credential",
    "-environment",
    "-erroraction",
    "-errorvariable",
    "-informationaction",
    "-informationvariable",
    "-outbuffer",
    "-outvariable",
    "-pipelinevariable",
    "-progressaction",
    "-redirectstandarderror",
    "-redirectstandardinput",
    "-redirectstandardoutput",
    "-verb",
    "-warningaction",
    "-warningvariable",
    "-windowstyle",
    "-workingdirectory",
];
const SKIPPABLE_SUDO_PROBES: &[&str] = &["[", "[[", "test", "true"];
const NON_PROGRAM_PREFIX_CHARACTERS: &str = "<>(){}[];|&$`#!%@:";
const NON_PROGRAM_SUFFIX_CHARACTERS: &str = "){]}`";

const NON_DESCRIPTIVE_SHELL_PROGRAMS: &[&str] = &[
    "!",
    "#",
    ".",
    ":",
    "[",
    "[[",
    "alias",
    "and",
    "autoload",
    "begin",
    "bg",
    "bind",
    "bindkey",
    "break",
    "builtin",
    "caller",
    "case",
    "catch",
    "cd",
    "command",
    "compgen",
    "complete",
    "compopt",
    "continue",
    "coproc",
    "declare",
    "dirs",
    "disown",
    "do",
    "done",
    "elif",
    "else",
    "enable",
    "end",
    "esac",
    "eval",
    "exec",
    "exit",
    "export",
    "false",
    "fc",
    "fg",
    "fi",
    "finally",
    "for",
    "foreach",
    "function",
    "getopts",
    "history",
    "if",
    "in",
    "jobs",
    "let",
    "local",
    "logout",
    "mapfile",
    "nocorrect",
    "noglob",
    "not",
    "or",
    "popd",
    "pushd",
    "read",
    "readarray",
    "readonly",
    "repeat",
    "return",
    "select",
    "set",
    "setopt",
    "shift",
    "shopt",
    "source",
    "switch",
    "suspend",
    "test",
    "then",
    "time",
    "times",
    "trap",
    "try",
    "true",
    "type",
    "typeset",
    "ulimit",
    "umask",
    "unalias",
    "until",
    "unset",
    "unsetopt",
    "wait",
    "while",
];

const TERMINAL_SHELL_PROGRAMS: &[&str] = &[
    "and", "begin", "break", "case", "catch", "continue", "coproc", "do", "done", "elif", "else",
    "end", "esac", "exec", "exit", "false", "fi", "finally", "for", "foreach", "function", "if",
    "in", "not", "or", "repeat", "return", "select", "switch", "then", "try", "until", "while",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommandProgramContext {
    Exec,
    Shell,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommandWrapper {
    Env,
    Sudo,
}

struct PowerShellAssignment {
    matched: bool,
    program: Option<String>,
}

struct WindowsShellPayload {
    matched: bool,
    program: Option<String>,
}

struct LiteralAssignmentProgram {
    name: String,
    program: Option<String>,
}

fn wrapper_options_with_value(wrapper: CommandWrapper) -> &'static [&'static str] {
    match wrapper {
        CommandWrapper::Env => &["-C", "--chdir", "-S", "--split-string", "-u", "--unset"],
        CommandWrapper::Sudo => &[
            "-C",
            "--close-from",
            "-D",
            "--chdir",
            "-g",
            "--group",
            "-u",
            "--user",
        ],
    }
}

fn wrapper_flags(wrapper: CommandWrapper) -> &'static [&'static str] {
    match wrapper {
        CommandWrapper::Env => &[
            "-0",
            "--null",
            "-i",
            "--ignore-environment",
            "--debug",
            "-v",
        ],
        CommandWrapper::Sudo => &[
            "-A",
            "--askpass",
            "-b",
            "--background",
            "-E",
            "-H",
            "-i",
            "-n",
            "-S",
        ],
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.is_empty())
}

fn last_path_segment(token: &str) -> &str {
    token.split(['\\', '/']).next_back().unwrap_or("")
}

fn strip_exe_ascii_ci(token: &str) -> &str {
    let bytes = token.as_bytes();
    if bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".exe") {
        &token[..token.len() - 4]
    } else {
        token
    }
}

fn fold_ci_char(c: char) -> char {
    if c == '\u{17f}' {
        's'
    } else if c == '\u{212a}' {
        'k'
    } else {
        c.to_ascii_lowercase()
    }
}

fn strip_unicode_ci_prefix<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let mut iter = text.char_indices();
    let mut end = 0usize;
    for expected in word.chars() {
        let (index, c) = iter.next()?;
        if fold_ci_char(c) != expected {
            return None;
        }
        end = index + c.len_utf8();
    }
    Some(&text[end..])
}

fn is_ascii_identifier(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_assignment_prefix(token: &str) -> bool {
    let bytes = token.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    let mut index = 1usize;
    while index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_') {
        index += 1;
    }
    if bytes.get(index) == Some(&b'+') {
        index += 1;
    }
    bytes.get(index) == Some(&b'=')
}

fn is_timeout_duration(token: &str) -> bool {
    let bytes = token.as_bytes();
    let core = match bytes.last() {
        Some(b's' | b'm' | b'h' | b'd') => &bytes[..bytes.len() - 1],
        _ => bytes,
    };
    if core.is_empty() {
        return false;
    }
    let mut index = 0usize;
    let mut digits_before = 0usize;
    while index < core.len() && core[index].is_ascii_digit() {
        index += 1;
        digits_before += 1;
    }
    if index < core.len() && core[index] == b'.' {
        index += 1;
        let mut digits_after = 0usize;
        while index < core.len() && core[index].is_ascii_digit() {
            index += 1;
            digits_after += 1;
        }
        index == core.len() && (digits_before > 0 || digits_after > 0)
    } else {
        index == core.len() && digits_before > 0
    }
}

fn is_script_option(token: &str) -> bool {
    let Some(rest) = token.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| "adkpqr".contains(c))
}

fn is_arch_option(token: &str) -> bool {
    matches!(token, "-arm64" | "-arm64e" | "-i386" | "-x86_64")
}

fn only_chars_in(value: &str, allowed: &str) -> bool {
    value.chars().all(|character| allowed.contains(character))
}

fn option_wrapper_option(wrapper: &str, option: &str) -> Option<bool> {
    match wrapper {
        "stdbuf" => {
            if matches!(
                option,
                "-i" | "-o" | "-e" | "--input" | "--output" | "--error"
            ) {
                return Some(true);
            }
            if ["--input=", "--output=", "--error="].iter().any(|prefix| {
                option
                    .strip_prefix(prefix)
                    .is_some_and(|value| !value.is_empty())
            }) {
                return Some(false);
            }
            let rest = option.strip_prefix('-')?;
            let mut chars = rest.chars();
            (matches!(chars.next(), Some('i' | 'o' | 'e')) && chars.next().is_some())
                .then_some(false)
        }
        "setsid" => {
            if matches!(option, "--ctty" | "--fork" | "--wait") {
                return Some(false);
            }
            let rest = option.strip_prefix('-')?;
            (!rest.is_empty() && only_chars_in(rest, "cfw")).then_some(false)
        }
        "caffeinate" => {
            let rest = option.strip_prefix('-')?;
            if rest.is_empty() {
                return None;
            }
            if only_chars_in(rest, "dimsu") {
                return Some(false);
            }
            let (split, marker) = rest
                .char_indices()
                .find(|(_, character)| !"dimsu".contains(*character))?;
            if !matches!(marker, 't' | 'w') {
                return None;
            }
            let after = &rest[split + 1..];
            if after.is_empty() {
                Some(true)
            } else if after.chars().all(|character| character.is_ascii_digit()) {
                Some(false)
            } else {
                None
            }
        }
        "ionice" => {
            if matches!(
                option,
                "-c" | "-n" | "-tc" | "-tn" | "--class" | "--classdata"
            ) {
                return Some(true);
            }
            if option == "-t" || option == "--ignore" {
                return Some(false);
            }
            if ["--class=", "--classdata="].iter().any(|prefix| {
                option
                    .strip_prefix(prefix)
                    .is_some_and(|value| !value.is_empty())
            }) {
                return Some(false);
            }
            let rest = option.strip_prefix('-')?;
            let body = rest.strip_prefix('t').unwrap_or(rest);
            let mut chars = body.chars();
            (matches!(chars.next(), Some('c' | 'n')) && chars.next().is_some()).then_some(false)
        }
        _ => None,
    }
}

fn time_wrapper_option(option: &str) -> Option<bool> {
    if matches!(
        option,
        "--append" | "--portability" | "--quiet" | "--verbose"
    ) {
        return Some(false);
    }
    if matches!(option, "--format" | "--output") {
        return Some(true);
    }
    if ["--format=", "--output="].iter().any(|prefix| {
        option
            .strip_prefix(prefix)
            .is_some_and(|value| !value.is_empty())
    }) {
        return Some(false);
    }
    let rest = option.strip_prefix('-')?;
    if rest.is_empty() || rest.starts_with('-') {
        return None;
    }
    let chars: Vec<char> = rest.chars().collect();
    let last = *chars.last()?;
    if matches!(last, 'f' | 'o')
        && chars[..chars.len() - 1]
            .iter()
            .all(|character| "ahlpqv".contains(*character))
    {
        return Some(true);
    }
    if only_chars_in(rest, "ahlpqv") {
        return Some(false);
    }
    let completer = rest.char_indices().find(|(index, character)| {
        matches!(character, 'f' | 'o')
            && rest[..*index]
                .chars()
                .all(|prefix| "ahlpqv".contains(prefix))
            && index + 1 < rest.len()
    });
    completer.map(|_| false)
}

fn option_wrapper_command_index(wrapper: &str, tokens: &[String], index: usize) -> Option<usize> {
    let mut target_index = index + 1;
    loop {
        let option = tokens.get(target_index).map(String::as_str)?;
        if option == "--" {
            return tokens.get(target_index + 1).map(|_| target_index + 1);
        }
        if !option.starts_with('-') {
            return (!option.is_empty()).then_some(target_index);
        }
        if option_wrapper_option(wrapper, option)? {
            target_index += 2;
        } else {
            target_index += 1;
        }
    }
}

fn time_wrapper_command_index(tokens: &[String], index: usize) -> Option<usize> {
    let mut target_index = index + 1;
    loop {
        if let Some(next) = index_after_shell_redirection(tokens, target_index) {
            if next > tokens.len() {
                return None;
            }
            target_index = next;
            continue;
        }
        let option = tokens.get(target_index).map(String::as_str)?;
        if option == "--" {
            return tokens.get(target_index + 1).map(|_| target_index + 1);
        }
        if !option.starts_with('-') {
            return (!option.is_empty()).then_some(target_index);
        }
        if time_wrapper_option(option)? {
            target_index += 2;
        } else {
            target_index += 1;
        }
    }
}

fn transparent_wrapper_command_index(
    wrapper: &str,
    tokens: &[String],
    index: usize,
) -> Option<usize> {
    if matches!(wrapper, "stdbuf" | "setsid" | "caffeinate" | "ionice") {
        return option_wrapper_command_index(wrapper, tokens, index);
    }
    if matches!(wrapper, "time" | "gtime") {
        return time_wrapper_command_index(tokens, index);
    }
    match wrapper {
        "bundle" => {
            if tokens.get(index + 1).map(String::as_str) == Some("exec")
                && tokens.get(index + 2).is_some()
            {
                Some(index + 2)
            } else {
                None
            }
        }
        "nohup" => {
            let mut target_index = index + 1;
            if tokens.get(target_index).map(String::as_str) == Some("--") {
                target_index += 1;
            }
            let target = tokens.get(target_index)?;
            (!target.is_empty() && !target.starts_with('-')).then_some(target_index)
        }
        "script" => {
            let option = tokens.get(index + 1).map(String::as_str).unwrap_or("");
            (is_script_option(option) && tokens.get(index + 3).is_some()).then_some(index + 3)
        }
        "arch" => {
            let next = tokens.get(index + 1).map(String::as_str).unwrap_or("");
            if is_arch_option(next) {
                return tokens.get(index + 2).map(|_| index + 2);
            }
            (next == "-arch" && tokens.get(index + 3).is_some()).then_some(index + 3)
        }
        "timeout" | "gtimeout" => {
            let next = tokens.get(index + 1).map(String::as_str).unwrap_or("");
            (is_timeout_duration(next) && tokens.get(index + 2).is_some()).then_some(index + 2)
        }
        _ => None,
    }
}

/// `staticProgramName`.
pub fn static_program_name(value: &str) -> Option<String> {
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        return None;
    }
    // /^[A-Za-z][A-Za-z0-9+.-]*:(?![\\/])/u
    let scheme_chars: Vec<char> = trimmed.chars().collect();
    let first = scheme_chars[0];
    if first.is_ascii_alphabetic() {
        let mut index = 1usize;
        while index < scheme_chars.len()
            && (scheme_chars[index].is_ascii_alphanumeric()
                || matches!(scheme_chars[index], '+' | '.' | '-'))
        {
            index += 1;
        }
        if scheme_chars.get(index) == Some(&':') {
            let after_colon = scheme_chars.get(index + 1);
            if after_colon != Some(&'\\') && after_colon != Some(&'/') {
                return None;
            }
        }
    }
    let program = last_path_segment(trimmed);
    if program.is_empty() {
        return None;
    }
    if program.chars().any(is_js_space) && !trimmed.contains(['\\', '/']) {
        return None;
    }
    let first_program_char = program.chars().next()?;
    let last_program_char = program.chars().next_back()?;
    if NON_PROGRAM_PREFIX_CHARACTERS.contains(first_program_char)
        || NON_PROGRAM_SUFFIX_CHARACTERS.contains(last_program_char)
    {
        return None;
    }
    Some(program.to_owned())
}

fn leading_power_shell_literal(command: &str) -> Option<String> {
    let input = js_trim_start(command);
    let quote = input.chars().next();
    if quote != Some('"') && quote != Some('\'') {
        let leading: String = input.chars().take_while(|c| !is_js_space(*c)).collect();
        return static_program_name(&leading);
    }
    let quote = quote?;
    let chars: Vec<char> = input.chars().collect();
    let mut value = String::new();
    let mut index = 1usize;
    while index < chars.len() {
        let character = chars[index];
        if character == '`' && index + 1 < chars.len() {
            value.push(chars[index + 1]);
            index += 2;
            continue;
        }
        if character == quote {
            if quote == '\'' && chars.get(index + 1) == Some(&'\'') {
                value.push('\'');
                index += 2;
                continue;
            }
            return static_program_name(&value);
        }
        value.push(character);
        index += 1;
    }
    None
}

fn power_shell_call_operator_program_name(command: &str) -> Option<Option<String>> {
    let trimmed = js_trim_start(command);
    let after_ampersand = trimmed.strip_prefix('&')?;
    let after_space = js_trim_start(after_ampersand);
    if after_space.len() == after_ampersand.len() {
        return None;
    }
    Some(leading_power_shell_literal(after_space))
}

fn matches_ordered_ps_value(value: &str) -> bool {
    let after_optional = match strip_unicode_ci_prefix(value, "[ordered]") {
        Some(after) => js_trim_start(after),
        None => value,
    };
    let Some(after_at) = after_optional.strip_prefix('@') else {
        return false;
    };
    let after_space = js_trim_start(after_at);
    after_space.starts_with(['{', '('])
}

fn direct_ps_command(value: &str) -> Option<String> {
    let mut rest = value;
    if let Some(after) = value.strip_prefix("@(").or_else(|| value.strip_prefix('(')) {
        rest = js_trim_start(after);
    }
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut ends = vec![first.len_utf8()];
    for (index, c) in chars {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') {
            ends.push(index + c.len_utf8());
        } else {
            break;
        }
    }
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    for end in ends.into_iter().rev() {
        let last = rest[..end].chars().next_back()?;
        let next = rest[end..].chars().next();
        let boundary = is_word(last) != next.is_some_and(is_word);
        if boundary {
            return Some(rest[..end].to_owned());
        }
    }
    None
}

fn power_shell_assignment_program_name(
    command: &str,
    depth: i64,
    remaining_command: Option<&str>,
    segments_remaining: i64,
) -> PowerShellAssignment {
    let not_matched = PowerShellAssignment {
        matched: false,
        program: None,
    };
    let Some(after_dollar) = js_trim_start(command).strip_prefix('$') else {
        return not_matched;
    };
    let mut rest = after_dollar;
    let mut group: Option<&str> = None;
    for word in ["env", "global", "local", "script"] {
        if let Some(after_word) = strip_unicode_ci_prefix(rest, word)
            && let Some(after_colon) = after_word.strip_prefix(':')
        {
            group = Some(word);
            rest = after_colon;
            break;
        }
    }
    let mut chars = rest.char_indices();
    let Some((_, first)) = chars.next() else {
        return not_matched;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return not_matched;
    }
    let mut identifier_end = first.len_utf8();
    for (index, c) in chars {
        if c.is_ascii_alphanumeric() || c == '_' {
            identifier_end = index + c.len_utf8();
        } else {
            break;
        }
    }
    let after_identifier = js_trim_start(&rest[identifier_end..]);
    let Some(after_equals) = after_identifier.strip_prefix('=') else {
        return not_matched;
    };
    let value = js_trim(js_trim_start(after_equals));

    if group == Some("env") {
        return PowerShellAssignment {
            matched: true,
            program: non_empty(remaining_command).and_then(|remaining| {
                command_program_name_internal(
                    remaining,
                    depth,
                    CommandProgramContext::Shell,
                    segments_remaining - 1,
                )
            }),
        };
    }
    if matches_ordered_ps_value(value) {
        return PowerShellAssignment {
            matched: true,
            program: None,
        };
    }
    if let Some(called_program) = power_shell_call_operator_program_name(value) {
        return PowerShellAssignment {
            matched: true,
            program: called_program,
        };
    }
    if let Some(direct_command) = direct_ps_command(value)
        && !NON_DESCRIPTIVE_SHELL_PROGRAMS.contains(&direct_command.to_lowercase().as_str())
    {
        let parsed_command = command_program_name_internal(
            value,
            depth + 1,
            CommandProgramContext::Shell,
            segments_remaining,
        );
        return PowerShellAssignment {
            matched: true,
            program: parsed_command.or(Some(direct_command)),
        };
    }
    PowerShellAssignment {
        matched: true,
        program: non_empty(remaining_command).and_then(|remaining| {
            command_program_name_internal(
                remaining,
                depth,
                CommandProgramContext::Shell,
                segments_remaining - 1,
            )
        }),
    }
}

fn windows_shell_payload_program_name(
    shell: &str,
    tokens: &[String],
    start: usize,
    depth: i64,
    remaining_command: Option<&str>,
    separator: Option<&str>,
    segments_remaining: i64,
) -> WindowsShellPayload {
    let parse_payload = |payload: Option<&str>| -> Option<String> {
        let payload = non_empty(payload)?;
        let command = match (non_empty(remaining_command), non_empty(separator)) {
            (Some(remaining), Some(separator)) => format!("{payload} {separator} {remaining}"),
            _ => payload.to_owned(),
        };
        command_program_name_internal(
            &command,
            depth + 1,
            CommandProgramContext::Shell,
            segments_remaining,
        )
    };

    if shell == "cmd" || shell == "cmd.exe" {
        let mut index = start;
        while index < tokens.len() {
            let option = tokens[index].to_lowercase();
            if option == "/c" || option == "/k" {
                let payload = tokens.get(index + 1).map(String::as_str);
                return WindowsShellPayload {
                    matched: true,
                    program: parse_payload(payload),
                };
            }
            index += 1;
        }
        return WindowsShellPayload {
            matched: false,
            program: None,
        };
    }

    let mut index = start;
    while index < tokens.len() {
        let option = tokens[index].to_lowercase();
        if option == "-command" || option == "-c" {
            let payload = tokens.get(index + 1).map(String::as_str);
            return WindowsShellPayload {
                matched: true,
                program: parse_payload(payload),
            };
        }
        if option == "-file" || option == "-f" {
            let value = tokens.get(index + 1).map(String::as_str).unwrap_or("");
            return WindowsShellPayload {
                matched: true,
                program: static_program_name(value),
            };
        }
        if option == "-encodedcommand" || option == "-enc" || option == "-e" {
            return WindowsShellPayload {
                matched: true,
                program: None,
            };
        }
        if POWERSHELL_OPTIONS_WITH_VALUE.contains(&option.as_str()) {
            index += 2;
            continue;
        }
        if POWERSHELL_FLAGS.contains(&option.as_str()) {
            index += 1;
            continue;
        }
        if !option.starts_with('-') {
            return WindowsShellPayload {
                matched: true,
                program: static_program_name(&tokens[index]),
            };
        }
        index += 1;
    }
    WindowsShellPayload {
        matched: false,
        program: None,
    }
}

fn start_process_program_name(tokens: &[String], start: usize) -> Option<String> {
    let mut index = start;
    while index < tokens.len() {
        let token = &tokens[index];
        let option = token.to_lowercase();
        if option == "-filepath" {
            let value = tokens.get(index + 1).map(String::as_str).unwrap_or("");
            return static_program_name(value);
        }
        if START_PROCESS_FLAGS.contains(&option.as_str()) {
            index += 1;
            continue;
        }
        if START_PROCESS_OPTIONS_WITH_VALUE.contains(&option.as_str()) {
            tokens.get(index + 1)?;
            index += 2;
            continue;
        }
        if token.starts_with('-') {
            return None;
        }
        return static_program_name(token);
    }
    None
}

fn literal_assignment_program(token: &str) -> Option<LiteralAssignmentProgram> {
    let equals_index = token.find('=')?;
    let name = &token[..equals_index];
    if !is_ascii_identifier(name) {
        return None;
    }
    let mut value = js_trim(&token[equals_index + 1..]).to_owned();
    if value.is_empty() || value.contains(['$', '`']) {
        return Some(LiteralAssignmentProgram {
            name: name.to_owned(),
            program: None,
        });
    }
    if value.starts_with('(') && value.ends_with(')') && value.len() >= 2 {
        let inner = &value[1..value.len() - 1];
        value = tokenize_shell_command(inner)
            .and_then(|tokens| tokens.first().cloned())
            .unwrap_or_default();
    } else if value.chars().any(is_js_space) && !value.contains(['\\', '/']) {
        return Some(LiteralAssignmentProgram {
            name: name.to_owned(),
            program: None,
        });
    }
    Some(LiteralAssignmentProgram {
        name: name.to_owned(),
        program: static_program_name(&value),
    })
}

fn referenced_command_alias(token: &str) -> Option<String> {
    let rest = token.strip_prefix('$')?;
    if let Some(inner) = rest
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
    {
        let inner = inner.strip_suffix("[@]").unwrap_or(inner);
        is_ascii_identifier(inner).then(|| inner.to_owned())
    } else {
        is_ascii_identifier(rest).then(|| rest.to_owned())
    }
}

fn literal_command_alias_program_name(command: &str) -> Option<String> {
    let mut aliases: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut remaining_command: Option<String> = Some(command.to_owned());
    let mut control_flow_depth: i64 = 0;

    let mut segment_count = 0usize;
    while let Some(remaining) = remaining_command.as_deref() {
        if segment_count >= 64 {
            break;
        }
        segment_count += 1;
        let command_without_comments = command_without_leading_shell_comments(remaining)?;
        let command_split = split_first_shell_command(&command_without_comments);
        let tokens = tokenize_shell_command(&without_shell_line_continuations(
            &command_split.first_command,
        ))?;

        let mut command_index = if tokens.first().map(String::as_str) == Some("do")
            || tokens.first().map(String::as_str) == Some("then")
        {
            1
        } else {
            0
        };
        while command_index < tokens.len() {
            if let Some(index_after) = index_after_shell_redirection(&tokens, command_index)
                && index_after <= tokens.len()
            {
                command_index = index_after;
                continue;
            }
            if is_assignment_prefix(tokens.get(command_index).map(String::as_str).unwrap_or("")) {
                command_index += 1;
                continue;
            }
            break;
        }

        let reference_token = tokens.get(command_index).map(String::as_str).unwrap_or("");
        if let Some(alias_name) = referenced_command_alias(reference_token)
            && let Some(aliased_program) = aliases.get(&alias_name)
        {
            return Some(aliased_program.clone());
        }

        let leading_token = tokens.first().map(String::as_str);
        if matches!(leading_token, Some("fi" | "done" | "esac")) {
            control_flow_depth = (control_flow_depth - 1).max(0);
        }
        if matches!(
            leading_token,
            Some("if" | "for" | "while" | "until" | "select" | "case")
        ) {
            control_flow_depth += 1;
        }

        if control_flow_depth == 0 && leading_token == Some("unset") {
            for name in tokens.iter().skip(1) {
                aliases.remove(name);
            }
        }

        let assignment_start = if leading_token == Some("export") {
            1
        } else {
            0
        };
        let assignments: Vec<Option<LiteralAssignmentProgram>> = tokens
            .iter()
            .skip(assignment_start)
            .map(|token| literal_assignment_program(token))
            .collect();
        if control_flow_depth == 0
            && !assignments.is_empty()
            && assignments.iter().all(Option::is_some)
        {
            for assignment in assignments.into_iter().flatten() {
                match assignment.program {
                    Some(program) if !program.is_empty() => {
                        aliases.insert(assignment.name, program);
                    }
                    _ => {
                        aliases.remove(&assignment.name);
                    }
                }
            }
        }

        remaining_command = command_split.remaining_command;
    }
    None
}

fn is_exec_short_option(option: &str) -> bool {
    match option.strip_prefix('-') {
        Some(rest) if !rest.is_empty() => {
            // /^-[cl]+$/
            rest.chars().all(|c| c == 'c' || c == 'l')
        }
        _ => false,
    }
}

fn is_letter_after_dash_option(option: &str) -> bool {
    // /^-[A-Za-z].+/u: '-', an ASCII letter, then at least one char that is not a line terminator.
    let mut chars = option.chars();
    if chars.next() != Some('-') {
        return false;
    }
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    chars
        .next()
        .is_some_and(|c| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

fn wrapped_shell_command_program_name(
    wrapper: &str,
    tokens: &[String],
    start: usize,
    depth: i64,
    remaining_command: Option<&str>,
    segments_remaining: i64,
) -> Option<String> {
    let mut index = start;

    if wrapper == "command" {
        while index < tokens.len() {
            let option = tokens[index].as_str();
            if option == "--" {
                index += 1;
                break;
            }
            if !option.starts_with('-') || option == "-" {
                break;
            }
            if option != "-p" {
                return None;
            }
            index += 1;
        }
    } else if wrapper == "builtin" {
        if tokens.get(index).map(String::as_str) == Some("--") {
            index += 1;
        } else if tokens
            .get(index)
            .is_some_and(|token| token.starts_with('-'))
        {
            return None;
        }
    } else if wrapper == "exec" {
        while index < tokens.len() {
            let option = tokens[index].as_str();
            if option == "--" {
                index += 1;
                break;
            }
            if option == "-a" {
                tokens.get(index + 1)?;
                index += 2;
                continue;
            }
            if is_letter_after_dash_option(option) || is_exec_short_option(option) {
                index += 1;
                continue;
            }
            if option.starts_with('-') && option != "-" {
                return None;
            }
            break;
        }
    }

    let wrapped_tokens: &[String] = if index >= tokens.len() {
        &[]
    } else {
        &tokens[index..]
    };
    if wrapped_tokens.is_empty() {
        return None;
    }
    let mut target_index = 0usize;
    while target_index < wrapped_tokens.len() {
        match index_after_shell_redirection(wrapped_tokens, target_index) {
            Some(index_after) if index_after <= wrapped_tokens.len() => {
                target_index = index_after;
            }
            _ => break,
        }
    }
    let target = wrapped_tokens.get(target_index);
    if target.is_some_and(|token| is_assignment_prefix(token)) {
        return None;
    }

    let wrapped_program = command_program_name_internal(
        &serialize_shell_tokens(wrapped_tokens),
        depth + 1,
        if wrapper == "exec" {
            CommandProgramContext::Exec
        } else {
            CommandProgramContext::Shell
        },
        segments_remaining,
    );
    if wrapped_program.is_some() {
        return wrapped_program;
    }

    if wrapper != "exec"
        && let Some(target) = target
        && *target == target.to_lowercase()
        && NON_DESCRIPTIVE_SHELL_PROGRAMS.contains(&target.as_str())
        && !TERMINAL_SHELL_PROGRAMS.contains(&target.as_str())
        && let Some(remaining) = non_empty(remaining_command)
    {
        return command_program_name_internal(
            remaining,
            depth,
            CommandProgramContext::Shell,
            segments_remaining - 1,
        );
    }
    None
}

fn matches_power_shell_control_keyword(command: &str) -> bool {
    for keyword in [
        "catch", "finally", "for", "foreach", "function", "if", "param", "switch", "try", "while",
    ] {
        if let Some(after_keyword) = strip_unicode_ci_prefix(command, keyword) {
            let after_space = js_trim_start(after_keyword);
            if after_space.starts_with(['{', '(']) {
                return true;
            }
        }
    }
    false
}

fn starts_with_function_definition(command: &str) -> bool {
    // /^[A-Za-z_][A-Za-z0-9_]*\s*\(\s*\)\s*\{/u
    let bytes = command.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    let mut index = 1usize;
    while index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_') {
        index += 1;
    }
    // \s*
    while let Some(c) = command[index..].chars().next() {
        if is_js_space(c) {
            index += c.len_utf8();
        } else {
            break;
        }
    }
    if bytes.get(index) != Some(&b'(') {
        return false;
    }
    index += 1;
    while let Some(c) = command[index..].chars().next() {
        if is_js_space(c) {
            index += c.len_utf8();
        } else {
            break;
        }
    }
    if bytes.get(index) != Some(&b')') {
        return false;
    }
    index += 1;
    while let Some(c) = command[index..].chars().next() {
        if is_js_space(c) {
            index += c.len_utf8();
        } else {
            break;
        }
    }
    bytes.get(index) == Some(&b'{')
}

fn starts_power_shell_here_string(text: &str) -> bool {
    let rest = js_trim_start(text);
    let Some(after_at) = rest.strip_prefix('@') else {
        return false;
    };
    let Some(after_quote) = after_at.strip_prefix(['"', '\'']) else {
        return false;
    };
    after_quote.starts_with('\n') || after_quote.starts_with("\r\n")
}

fn match_windows_path_prefix(command: &str) -> Option<String> {
    // /^\s*((?:\.{1,2}|%[A-Za-z_][A-Za-z0-9_]*%|\$env:[A-Za-z_][A-Za-z0-9_]*)\\\S+)/iu
    let trimmed = js_trim_start(command);
    let mut consumed = 0usize;
    let matched_prefix = if trimmed.starts_with("..") || trimmed.starts_with('.') {
        let dots = if trimmed.starts_with("..") { 2 } else { 1 };
        consumed = dots;
        true
    } else if let Some(after_percent) = trimmed.strip_prefix('%') {
        let mut chars = after_percent.char_indices();
        let (_, first) = chars.next()?;
        if !(first.is_ascii_alphabetic() || first == '_') {
            return None;
        }
        let mut end = first.len_utf8();
        for (index, c) in chars {
            if c.is_ascii_alphanumeric() || c == '_' {
                end = index + c.len_utf8();
            } else {
                break;
            }
        }
        after_percent[end..].strip_prefix('%')?;
        consumed = 1 + end + 1;
        true
    } else if let Some(after_dollar) = trimmed.strip_prefix('$') {
        let after_env_colon =
            strip_unicode_ci_prefix(after_dollar, "env").and_then(|rest| rest.strip_prefix(':'))?;
        let mut chars = after_env_colon.char_indices();
        let (_, first) = chars.next()?;
        if !(first.is_ascii_alphabetic() || first == '_') {
            return None;
        }
        let mut end = first.len_utf8();
        for (index, c) in chars {
            if c.is_ascii_alphanumeric() || c == '_' {
                end = index + c.len_utf8();
            } else {
                break;
            }
        }
        consumed = 1 + "env".len() + 1 + end;
        true
    } else {
        false
    };
    if !matched_prefix {
        return None;
    }
    let rest = trimmed.get(consumed..)?;
    let after_backslash = rest.strip_prefix('\\')?;
    let non_space_len: usize = after_backslash
        .chars()
        .take_while(|c| !is_js_space(*c))
        .map(char::len_utf8)
        .sum();
    if non_space_len == 0 {
        return None;
    }
    Some(trimmed[..consumed + 1 + non_space_len].to_owned())
}

fn non_descriptive_token_program(token_program: &str) -> bool {
    NON_PROGRAM_PREFIX_CHARACTERS.contains(token_program.chars().next().unwrap_or('\0'))
        || NON_PROGRAM_SUFFIX_CHARACTERS.contains(token_program.chars().next_back().unwrap_or('\0'))
        || token_program.ends_with("()")
        || is_parenthesized_function_token(token_program)
}

fn is_parenthesized_function_token(token: &str) -> bool {
    // /^[A-Za-z_][A-Za-z0-9_]*\(\)\{$/
    let Some(prefix) = token.strip_suffix("(){") else {
        return false;
    };
    !prefix.is_empty() && is_ascii_identifier(prefix)
}

fn parse_command_program_name(
    command: &str,
    depth: i64,
    context: CommandProgramContext,
    segments_remaining: i64,
) -> Option<String> {
    if depth >= 8 || segments_remaining <= 0 {
        return None;
    }
    let command_without_comments = command_without_leading_shell_comments(command)?;
    if matches_power_shell_control_keyword(&command_without_comments) {
        return None;
    }
    if starts_with_function_definition(&command_without_comments) {
        return None;
    }
    if command_without_comments.starts_with("[[") {
        return None;
    }
    let command_split = split_first_shell_command(&command_without_comments);
    if starts_power_shell_here_string(&command_split.first_command) {
        return non_empty(command_split.remaining_command.as_deref()).and_then(|remaining| {
            command_program_name_internal(
                remaining,
                depth,
                CommandProgramContext::Shell,
                segments_remaining - 1,
            )
        });
    }
    let power_shell_assignment = power_shell_assignment_program_name(
        &command_split.first_command,
        depth,
        command_split.remaining_command.as_deref(),
        segments_remaining,
    );
    if power_shell_assignment.matched {
        return power_shell_assignment.program;
    }
    if let Some(windows_path) = match_windows_path_prefix(&command_split.first_command) {
        return static_program_name(&windows_path);
    }
    let tokens = tokenize_shell_command(&without_shell_line_continuations(
        &command_split.first_command,
    ))?;
    let first_character = js_trim_start(&command_split.first_command).chars().next();
    if tokens.len() == 1
        && matches!(first_character, Some('"' | '\''))
        && tokens[0]
            .chars()
            .any(|c| is_js_space(c) || matches!(c, '(' | ')' | '='))
        && !tokens[0].contains(['\\', '/'])
    {
        return non_empty(command_split.remaining_command.as_deref()).and_then(|remaining| {
            command_program_name_internal(remaining, depth, context, segments_remaining - 1)
        });
    }

    let mut index = 0usize;
    let mut wrapper: Option<CommandWrapper> = None;
    let mut execution_context = context;
    let mut saw_assignment = false;
    let mut saw_redirection = false;

    while index < tokens.len() {
        let token = &tokens[index];
        if token.is_empty() {
            return None;
        }
        if let Some(index_after) = index_after_shell_redirection(&tokens, index) {
            if index_after > tokens.len() {
                return None;
            }
            saw_redirection = true;
            index = index_after;
            continue;
        }
        if is_assignment_prefix(token) {
            saw_assignment = true;
            index += 1;
            continue;
        }
        if execution_context == CommandProgramContext::Shell && token == ":" {
            return non_empty(command_split.remaining_command.as_deref()).and_then(|remaining| {
                command_program_name_internal(
                    remaining,
                    depth,
                    execution_context,
                    segments_remaining - 1,
                )
            });
        }
        let first_token_char = token.chars().next().unwrap_or('\0');
        if NON_PROGRAM_PREFIX_CHARACTERS.contains(first_token_char)
            && !(token.starts_with('$') && token.contains('/'))
        {
            return if execution_context == CommandProgramContext::Shell
                && token.starts_with('[')
                && let Some(remaining) = non_empty(command_split.remaining_command.as_deref())
            {
                command_program_name_internal(
                    remaining,
                    depth,
                    execution_context,
                    segments_remaining - 1,
                )
            } else {
                None
            };
        }
        let token_program = last_path_segment(token);
        let is_unqualified_token = token == token_program;
        if token_program == "env" || token_program == "sudo" {
            wrapper = Some(if token_program == "env" {
                CommandWrapper::Env
            } else {
                CommandWrapper::Sudo
            });
            execution_context = CommandProgramContext::Exec;
            index += 1;
            continue;
        }
        if wrapper.is_some() && token == "--" {
            wrapper = None;
            index += 1;
            continue;
        }
        if let Some(active_wrapper) = wrapper
            && token.starts_with('-')
        {
            if active_wrapper == CommandWrapper::Env && (token == "-S" || token == "--split-string")
            {
                let split_command = tokens.get(index + 1).map(String::as_str);
                return match split_command {
                    Some(split_command) if !split_command.is_empty() => {
                        command_program_name_internal(
                            split_command,
                            depth + 1,
                            execution_context,
                            segments_remaining,
                        )
                    }
                    _ => None,
                };
            }
            if active_wrapper == CommandWrapper::Env
                && let Some(split_command) = token.strip_prefix("--split-string=")
            {
                return command_program_name_internal(
                    split_command,
                    depth + 1,
                    execution_context,
                    segments_remaining,
                );
            }
            let options_with_value = wrapper_options_with_value(active_wrapper);
            if options_with_value.contains(&token.as_str()) {
                tokens.get(index + 1)?;
                index += 2;
                continue;
            }
            let flags = wrapper_flags(active_wrapper);
            if flags.contains(&token.as_str()) {
                index += 1;
                continue;
            }
            if let Some(equals_index) = token.find('=')
                && token.starts_with("--")
                && equals_index > 2
            {
                let prefix = &token[..equals_index];
                if !options_with_value.contains(&prefix) {
                    return None;
                }
                index += 1;
                continue;
            }
            if is_letter_after_dash_option(token) && !token.starts_with("--") {
                let mut consumes_next_token = false;
                let token_char_count = token.chars().count();
                for (option_index, option) in token.chars().skip(1).enumerate() {
                    let short_option = format!("-{option}");
                    if options_with_value.contains(&short_option.as_str()) {
                        consumes_next_token = option_index == token_char_count - 2;
                        break;
                    }
                    if !flags.contains(&short_option.as_str()) {
                        return None;
                    }
                }
                if consumes_next_token && tokens.get(index + 1).is_none() {
                    return None;
                }
                index += if consumes_next_token { 2 } else { 1 };
                continue;
            }
            return None;
        }
        let shell_program = strip_exe_ascii_ci(token_program).to_lowercase();
        if !token_program.is_empty()
            && SHELL_PROGRAMS.contains(&shell_program.as_str())
            && let Some(script_index) = shell_command_argument_index(&tokens, index + 1)
        {
            let script = tokens.get(script_index);
            return match script {
                Some(script) if !script.is_empty() => command_program_name_internal(
                    script,
                    depth + 1,
                    CommandProgramContext::Shell,
                    segments_remaining,
                ),
                _ => None,
            };
        }
        let lower_token_program = token_program.to_lowercase();
        if !lower_token_program.is_empty()
            && WINDOWS_SHELL_PROGRAMS.contains(&lower_token_program.as_str())
        {
            let payload = windows_shell_payload_program_name(
                &lower_token_program,
                &tokens,
                index + 1,
                depth,
                command_split.remaining_command.as_deref(),
                command_split.separator.as_deref(),
                segments_remaining,
            );
            if payload.matched {
                return payload.program;
            }
        }
        if lower_token_program == "start-process"
            && let Some(started_program) = start_process_program_name(&tokens, index + 1)
        {
            return Some(started_program);
        }
        if execution_context == CommandProgramContext::Shell
            && is_unqualified_token
            && !token_program.is_empty()
            && SHELL_PRECOMMAND_MODIFIERS.contains(&token_program)
        {
            index += 1;
            if token_program == "time" && tokens.get(index).map(String::as_str) == Some("-p") {
                index += 1;
            }
            if tokens.get(index).is_some_and(|next| next.starts_with('-')) {
                return None;
            }
            continue;
        }
        if !token_program.is_empty()
            && let Some(target_index) =
                transparent_wrapper_command_index(token_program, &tokens, index)
        {
            let wrapped_program = command_program_name_internal(
                &serialize_shell_tokens(&tokens[target_index.min(tokens.len())..]),
                depth + 1,
                CommandProgramContext::Exec,
                segments_remaining,
            );
            if wrapped_program.is_some() {
                return wrapped_program;
            }
        }
        if is_unqualified_token
            && !token_program.is_empty()
            && SHELL_COMMAND_WRAPPERS.contains(&token_program)
        {
            return wrapped_shell_command_program_name(
                token_program,
                &tokens,
                index + 1,
                depth,
                command_split.remaining_command.as_deref(),
                segments_remaining,
            );
        }
        let skippable_sudo_probe = wrapper == Some(CommandWrapper::Sudo)
            && !token_program.is_empty()
            && SKIPPABLE_SUDO_PROBES.contains(&token_program);
        if (execution_context == CommandProgramContext::Shell || skippable_sudo_probe)
            && is_unqualified_token
            && !token_program.is_empty()
            && NON_DESCRIPTIVE_SHELL_PROGRAMS.contains(&token_program)
            && (!TERMINAL_SHELL_PROGRAMS.contains(&token_program)
                || (token_program == "false" && command_split.separator.as_deref() != Some("&&")))
            && let Some(remaining) = non_empty(command_split.remaining_command.as_deref())
        {
            return command_program_name_internal(
                remaining,
                depth,
                CommandProgramContext::Shell,
                segments_remaining - 1,
            );
        }
        if execution_context == CommandProgramContext::Shell
            && is_unqualified_token
            && !lower_token_program.is_empty()
            && POWERSHELL_SETUP_PROGRAMS.contains(&lower_token_program.as_str())
            && let Some(remaining) = non_empty(command_split.remaining_command.as_deref())
        {
            return command_program_name_internal(
                remaining,
                depth,
                CommandProgramContext::Shell,
                segments_remaining - 1,
            );
        }
        if token_program.is_empty()
            || (is_unqualified_token && NON_DESCRIPTIVE_SHELL_PROGRAMS.contains(&token_program))
            || non_descriptive_token_program(token_program)
        {
            return None;
        }
        return Some(token_program.to_owned());
    }

    if (saw_assignment || saw_redirection)
        && wrapper.is_none()
        && let Some(remaining) = non_empty(command_split.remaining_command.as_deref())
    {
        return command_program_name_internal(
            remaining,
            depth,
            execution_context,
            segments_remaining - 1,
        );
    }
    None
}

fn command_program_name_internal(
    command: &str,
    depth: i64,
    context: CommandProgramContext,
    segments_remaining: i64,
) -> Option<String> {
    if segments_remaining <= 0 {
        return None;
    }
    if let Some(called_program) = power_shell_call_operator_program_name(command) {
        return called_program;
    }
    parse_command_program_name(command, depth, context, segments_remaining).or_else(|| {
        if context == CommandProgramContext::Shell {
            literal_command_alias_program_name(command)
        } else {
            None
        }
    })
}

/// `commandProgramName(command, depth)`. Call with `depth = 0` for the TypeScript default.
pub fn command_program_name(command: &str, depth: u32) -> Option<String> {
    command_program_name_internal(
        command,
        i64::from(depth),
        CommandProgramContext::Shell,
        MAX_COMMAND_SEGMENTS,
    )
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

    fn assert_program(input: &str, expected: Option<&str>) {
        assert_eq!(
            command_program_name(input, 0).as_deref(),
            expected,
            "{input:?}"
        );
    }

    #[test]
    fn names_the_program_of_shell_commands() {
        let cases: &[(&str, Option<&str>)] = &[
            (
                "/bin/bash --rcfile /tmp/config -c 'git status'",
                Some("git"),
            ),
            (
                "zsh -lc 'CI=1 env -u DEBUG sudo -u root vp test run'",
                Some("vp"),
            ),
            (
                r#""C:\Program Files\Git\bin\bash.exe" -lc "git status""#,
                Some("git"),
            ),
            (
                "/bin/zsh -lc 'git status\nsed -n '\"'1,20p' apps/web/src/components/DiffPanel.tsx\"",
                Some("git"),
            ),
            ("sudo -u root pnpm test", Some("pnpm")),
            ("zsh script.sh -c 'git status'", Some("zsh")),
            ("my-shell -c 'git status'", Some("my-shell")),
            ("$HOME/.bun/bin/bun test", Some("bun")),
            ("zsh -lc", None),
            ("zsh -lc 'git status", None),
            ("zsh -lc 'env'", None),
            ("if test -f package.json; then vp test; fi", None),
            ("[[ -f package.json ]]", None),
            ("test -f package.json", None),
            ("for file in *; do echo \"$file\"; done", None),
            ("check() { vp test; }", None),
            ("{ vp test; }", None),
            ("(( count += 1 ))", None),
            (". ./script.sh", None),
            ("export NODE_ENV=test", None),
            ("repeat 3 echo ok", None),
            ("return 1", None),
            ("true", None),
            (r#"rg -n "if|for|while" src"#, Some("rg")),
            ("vp test && git status", Some("vp")),
            ("echo `git status`", Some("echo")),
            ("cat <(rg needle src)", Some("cat")),
            ("cd packages/client-runtime && vp test run", Some("vp")),
            ("PATH+=:/tools npm test", Some("npm")),
            ("cd $(find . -type d | head -1) && git status", Some("git")),
            (
                "cd /tmp && # use the selected workspace\nnpm test",
                Some("npm"),
            ),
            ("cd ${ROOT:-path;with;semicolons} && bun test", Some("bun")),
            (
                "cd /path/to/repo && eval \"$(fnm env --shell zsh)\" && fnm use 26.13.1 && git commit -m \"msg\"",
                Some("fnm"),
            ),
            (
                "eval \"$(/opt/homebrew/bin/brew shellenv)\" && pnpm test",
                Some("pnpm"),
            ),
            ("source ~/.nvm/nvm.sh && nvm use", Some("nvm")),
            ("unset DEBUG; node app.js", Some("node")),
            (
                "/bin/zsh -lc 'source ~/.nvm/nvm.sh && nvm use'",
                Some("nvm"),
            ),
            ("timeout 10s python3 script.py", Some("python3")),
            ("arch -arch arm64 /opt/tools/check", Some("check")),
            (
                "timeout 60 script -q /dev/null env CI=1 node app.js",
                Some("node"),
            ),
            ("stdbuf -oL cargo test", Some("cargo")),
            ("stdbuf --output=L npm test", Some("npm")),
            ("setsid --wait npm run dev", Some("npm")),
            ("setsid -w npm run dev", Some("npm")),
            ("caffeinate -i sleep 30", Some("sleep")),
            ("caffeinate -t 30 npm test", Some("npm")),
            ("ionice -c2 -n0 npm run build", Some("npm")),
            ("ionice -c 2 -n 0 npm run build", Some("npm")),
            ("ionice --ignore -t make", Some("make")),
            ("/usr/bin/time 2>time.txt -l cargo test", Some("cargo")),
            (
                r#"/usr/bin/time -f "%M KB" -o time.txt cargo test"#,
                Some("cargo"),
            ),
            ("gtime -v make", Some("make")),
            ("command -v git", None),
            ("exec > output.log", None),
            ("env CI=1 cd /tmp && npm test", None),
            ("$PY scripts/check.py", None),
            ("& { Get-Process }", None),
            ("coproc npm test", None),
            ("hash --help", Some("hash")),
            ("Exec node app.js", Some("Exec")),
            ("CD /tmp && npm test", Some("CD")),
            (
                "# first comment\n  # second comment\ngit status",
                Some("git"),
            ),
            (">/tmp/log && npm test", Some("npm")),
            ("cd /tmp && 2>& 1 node app.js", Some("node")),
            ("cd /tmp && {output}>/tmp/log deno test", Some("deno")),
            (
                "cd /tmp <<-EOF\n\tnot-a-command\n\tEOF\nbun test",
                Some("bun"),
            ),
            ("cd /tmp <<A <<B\none\nA\ntwo\nB\ngit status", Some("git")),
            (
                "cd /tmp <<EOF && pnpm test\nnot-a-command\nEOF\nbun test",
                Some("pnpm"),
            ),
        ];
        for (input, expected) in cases {
            assert_program(input, *expected);
        }
    }

    #[test]
    fn bounds_nesting_depth_and_command_segments() {
        let mut command = "git status".to_owned();
        for _ in 0..9 {
            command = format!("sh -c '{}'", command.replace('\'', "'\\''"));
        }
        assert_program(&command, None);

        let mut segments = String::new();
        for index in 0..2000 {
            segments.push_str(&format!("export VALUE_{index}=configured;"));
        }
        segments.push_str("npm test");
        assert_program(&segments, None);
    }

    #[test]
    fn names_the_program_of_powershell_and_windows_commands() {
        let cases: &[(&str, Option<&str>)] = &[
            (
                r#"& 'C:\Program Files\Git\bin\git.exe' status"#,
                Some("git.exe"),
            ),
            (r#"& "C:\tools\rg.exe" -n x"#, Some("rg.exe")),
            ("$env:CI = '1'; npm test", Some("npm")),
            ("$x = Get-ChildItem .", Some("Get-ChildItem")),
            ("$x = @{ a = 1; b = 2 }", None),
            ("$cfg = & 'node' app.js", Some("node")),
            ("$x = 5; git status", Some("git")),
            ("$ENV:CI = 1; npm t", Some("npm")),
            (r#"pwsh -NoProfile -Command "git status""#, Some("git")),
            (r#"powershell -File .\build.ps1"#, Some("build.ps1")),
            ("powershell -EncodedCommand AAA", None),
            ("cmd /c npm test", Some("npm")),
            (r#"cmd.exe /k "dir""#, Some("dir")),
            ("Start-Process -FilePath notepad.exe", Some("notepad.exe")),
            ("Start-Process -Wait code", Some("code")),
            ("Start-Process -Verb RunAs pwsh", Some("pwsh")),
            (r#".\scripts\build.ps1 -Release"#, Some("build.ps1")),
            (r#"%ProgramFiles%\tool\x.exe run"#, Some("x.exe")),
            (r#"$env:LOCALAPPDATA\bin\y.exe"#, Some("y.exe")),
            ("@'\nhello\n'@; node x.js", Some("node")),
            (r#"set-location C:\x; npm test"#, Some("npm")),
            ("foreach ($x in $y) { }", None),
        ];
        for (input, expected) in cases {
            assert_program(input, *expected);
        }
    }

    #[test]
    fn names_the_program_through_aliases_and_wrappers() {
        let cases: &[(&str, Option<&str>)] = &[
            ("GIT=git; $GIT status", Some("git")),
            ("RG=(rg --json); ${RG[@]} x", Some("rg")),
            ("export TOOL=/usr/bin/jq; $TOOL .", Some("jq")),
            ("X=a; unset X; $X", None),
            (r#""hello world" && ls"#, Some("ls")),
            ("time -p cargo build", Some("cargo")),
            ("noglob git log", Some("git")),
            ("nohup -- python serve.py", Some("python")),
            ("bundle exec rspec", Some("rspec")),
            ("command -p git status", Some("git")),
            ("builtin echo hi", Some("echo")),
            ("exec -a name node app.js", Some("node")),
            ("exec -cl zsh", Some("zsh")),
            ("sudo -E -u root apt update", Some("apt")),
            ("sudo -Eu root apt update", Some("apt")),
            ("env -S 'node app.js'", Some("node")),
            ("env --split-string='deno run x'", Some("deno")),
            ("env --chdir=/x make", Some("make")),
            ("env --bogus=1 make", None),
            ("sudo -k true && npm i", None),
            ("false && npm test", None),
            ("false; npm test", Some("npm")),
            ("true || npm test", Some("npm")),
            ("function f() { x; }", None),
            ("f() { x; }", None),
            ("[[ -f x ]] && y", None),
            ("x=1 >out", None),
            ("x=1; y", Some("y")),
            ("LANG=C sort file", Some("sort")),
            ("/usr/bin/env python3 x.py", Some("python3")),
            ("~/bin/tool run", Some("tool")),
            ("https://example.com", Some("example.com")),
            ("a:b", Some("a:b")),
            (r#"C:\x\y.exe run"#, Some("y.exe")),
            ("'my prog' arg", Some("my prog")),
            (r#""C:\a b\c.exe""#, Some("c.exe")),
            (r#""weird(name)" x"#, None),
            ("", None),
            ("   ", None),
            ("SUDO x", Some("SUDO")),
            ("Sudo -u root ls", Some("Sudo")),
            ("echo hi", Some("echo")),
            ("ls -la", Some("ls")),
            ("npm", Some("npm")),
            ("./run.sh", Some("run.sh")),
        ];
        for (input, expected) in cases {
            assert_program(input, *expected);
        }
    }

    #[test]
    fn folds_unicode_case_where_typescript_uses_iu() {
        assert_program("\u{17f}witch (x) { }", None);
        assert_program("SWITCH (x) {}", None);
        assert_program("\u{17f}udo x", Some("\u{17f}udo"));
    }

    #[test]
    fn derives_static_program_names_from_paths_and_urls() {
        let cases: &[(&str, Option<&str>)] = &[
            ("", None),
            (" git ", Some("git")),
            ("a/b/c", Some("c")),
            (r#"C:\x\y.exe"#, Some("y.exe")),
            ("mailto:x", None),
            ("C:/x", Some("x")),
            ("a b", None),
            ("dir/a b", Some("a b")),
            ("$x", None),
            ("x)", None),
            ("(x", None),
            (r#"https:\\x"#, Some("x")),
        ];
        for (input, expected) in cases {
            assert_eq!(
                static_program_name(input).as_deref(),
                *expected,
                "{input:?}"
            );
        }
    }
}

const POWERSHELL_PROGRAMS: &[&str] = &["powershell", "pwsh"];

const POWERSHELL_VERBS: &[&str] = &[
    "Add",
    "Approve",
    "Assert",
    "Backup",
    "Block",
    "Build",
    "Checkpoint",
    "Clear",
    "Close",
    "Compare",
    "Complete",
    "Compress",
    "Confirm",
    "Connect",
    "Convert",
    "ConvertFrom",
    "ConvertTo",
    "Copy",
    "Debug",
    "Deny",
    "Deploy",
    "Disable",
    "Disconnect",
    "Dismount",
    "Edit",
    "Enable",
    "Enter",
    "Exit",
    "Expand",
    "Export",
    "Find",
    "ForEach",
    "Format",
    "Get",
    "Grant",
    "Group",
    "Hide",
    "Import",
    "Initialize",
    "Install",
    "Invoke",
    "Join",
    "Limit",
    "Lock",
    "Measure",
    "Merge",
    "Mount",
    "Move",
    "New",
    "Open",
    "Optimize",
    "Out",
    "Ping",
    "Pop",
    "Protect",
    "Publish",
    "Push",
    "Read",
    "Receive",
    "Redo",
    "Register",
    "Remove",
    "Rename",
    "Repair",
    "Request",
    "Reset",
    "Resize",
    "Resolve",
    "Restart",
    "Restore",
    "Resume",
    "Revoke",
    "Save",
    "Search",
    "Select",
    "Send",
    "Set",
    "Show",
    "Skip",
    "Sort",
    "Split",
    "Start",
    "Step",
    "Stop",
    "Submit",
    "Suspend",
    "Switch",
    "Sync",
    "Tee",
    "Test",
    "Trace",
    "Unblock",
    "Undo",
    "Uninstall",
    "Unlock",
    "Unprotect",
    "Unpublish",
    "Unregister",
    "Update",
    "Use",
    "Wait",
    "Watch",
    "Where",
    "Write",
];

fn is_capitalized_word(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_uppercase() => {}
        _ => return false,
    }
    for c in chars {
        if !c.is_ascii_lowercase() {
            return false;
        }
    }
    true
}

pub fn is_power_shell_cmdlet(word: &str) -> bool {
    let Some(dash) = word.find('-') else {
        return false;
    };
    let left = &word[..dash];
    let right = &word[dash + 1..];
    if right.is_empty() {
        return false;
    }
    let mut rc = right.chars();
    match rc.next() {
        Some(c) if c.is_ascii_uppercase() => {}
        _ => return false,
    }
    if !right.chars().all(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    if is_capitalized_word(left) && POWERSHELL_VERBS.contains(&left) {
        return true;
    }
    for i in 1..left.len() {
        if !left.is_char_boundary(i) {
            continue;
        }
        let (a, b) = left.split_at(i);
        if is_capitalized_word(a) && is_capitalized_word(b) && POWERSHELL_VERBS.contains(&left) {
            return true;
        }
    }
    false
}

fn after_last_slash(text: &str) -> &str {
    let slash = text.rfind('/').map(|i| i + 1).unwrap_or(0);
    let back = text.rfind('\\').map(|i| i + 1).unwrap_or(0);
    &text[slash.max(back)..]
}

fn strip_exe_ci(name: &str) -> &str {
    if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

fn strip_exe_cs_lowered(lower: &str) -> &str {
    if let Some(stripped) = lower.strip_suffix(".exe") {
        stripped
    } else {
        lower
    }
}

pub fn with_visible_control_characters(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        let code = ch as u32;
        if (0x0000..=0x0008).contains(&code)
            || code == 0x000b
            || code == 0x000c
            || (0x000e..=0x001f).contains(&code)
            || code == 0x007f
        {
            if code == 0x007f {
                out.push('\u{2421}');
            } else {
                out.push(char::from_u32(0x2400 + code).unwrap_or(ch));
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn windows_shell_script_index(shell: &str, tokens: &[String]) -> Option<usize> {
    let mut index = 1;
    while index < tokens.len() {
        let option = tokens[index].to_lowercase();
        if shell == "cmd" {
            if option == "/c" {
                return Some(index + 1);
            }
            if !option.starts_with('/') {
                return None;
            }
            index += 1;
            continue;
        }
        if option == "-command" || option == "-c" {
            return Some(index + 1);
        }
        if POWERSHELL_OPTIONS_WITH_VALUE.contains(&option.as_str()) {
            index += 2;
            continue;
        }
        if POWERSHELL_FLAGS.contains(&option.as_str()) {
            index += 1;
            continue;
        }
        return None;
    }
    None
}

fn without_shell_wrapper(command: &str) -> String {
    let trimmed = js_trim(command);
    let split = split_first_shell_command(trimmed);
    if split.remaining_command.is_some() {
        return trimmed.to_owned();
    }
    let Some(tokens) = tokenize_shell_command(trimmed) else {
        return trimmed.to_owned();
    };
    if tokens.is_empty() {
        return trimmed.to_owned();
    }
    let executable = tokens[0].as_str();
    let base = after_last_slash(executable);
    if base.is_empty() {
        return trimmed.to_owned();
    }
    let program = strip_exe_ci(base);
    if program.is_empty() {
        return trimmed.to_owned();
    }
    let script_index = if SHELL_PROGRAMS.contains(&program) {
        shell_command_argument_index(&tokens, 1)
    } else if WINDOWS_SHELL_PROGRAMS
        .iter()
        .any(|p| p.eq_ignore_ascii_case(executable) || p.eq_ignore_ascii_case(program))
    {
        windows_shell_script_index(&program.to_lowercase(), &tokens)
    } else {
        None
    };
    let Some(idx) = script_index else {
        return trimmed.to_owned();
    };
    if idx != tokens.len() - 1 {
        return trimmed.to_owned();
    }
    let script = tokens[idx].trim();
    if script.is_empty() {
        trimmed.to_owned()
    } else {
        script.to_owned()
    }
}

pub fn command_display_text(command: &str) -> String {
    with_visible_control_characters(&without_shell_wrapper(command))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandHighlightLanguage {
    Powershell,
    Shellscript,
}
impl CommandHighlightLanguage {
    pub fn as_str(self) -> &'static str {
        match self {
            CommandHighlightLanguage::Powershell => "powershell",
            CommandHighlightLanguage::Shellscript => "shellscript",
        }
    }
}

fn first_token_for_highlight(trimmed: &str) -> String {
    let mut idx = 0usize;
    let chars: Vec<char> = trimmed.chars().collect();
    if !chars.is_empty() && chars[0] == '&' {
        idx = 1;
        while idx < chars.len() && is_js_space(chars[idx]) {
            idx += 1;
        }
    }
    if idx >= chars.len() {
        return String::new();
    }
    if chars[idx] == '"' {
        let start = idx + 1;
        let mut j = start;
        while j < chars.len() && chars[j] != '"' {
            j += 1;
        }
        if j < chars.len() {
            return chars[start..j].iter().collect();
        } else {
            let mut s = String::new();
            let mut k = idx;
            while k < chars.len() && !is_js_space(chars[k]) {
                s.push(chars[k]);
                k += 1;
            }
            return s;
        }
    }
    if chars[idx] == '\'' {
        let start = idx + 1;
        let mut j = start;
        while j < chars.len() && chars[j] != '\'' {
            j += 1;
        }
        if j < chars.len() {
            return chars[start..j].iter().collect();
        } else {
            let mut s = String::new();
            let mut k = idx;
            while k < chars.len() && !is_js_space(chars[k]) {
                s.push(chars[k]);
                k += 1;
            }
            return s;
        }
    }
    let mut s = String::new();
    let mut k = idx;
    while k < chars.len() && !is_js_space(chars[k]) {
        s.push(chars[k]);
        k += 1;
    }
    s
}

fn is_powershell_script(command: &str) -> bool {
    let trimmed = js_trim(command);
    if trimmed.is_empty() {
        return false;
    }
    {
        let chars: Vec<char> = trimmed.chars().collect();
        if !chars.is_empty() && chars[0] == '&' {
            let mut i = 1;
            while i < chars.len() && is_js_space(chars[i]) {
                i += 1;
            }
            if i < chars.len() && !is_js_space(chars[i]) {
                return true;
            }
        }
    }
    let mut rest: Option<String> = Some(trimmed.to_owned());
    for _ in 0..MAX_COMMAND_SEGMENTS {
        let Some(r) = rest else { break };
        let split = split_first_shell_command(&r);
        let statement = js_trim(&split.first_command);
        if statement.is_empty() {
            rest = split.remaining_command;
            continue;
        }
        let lower = statement.to_lowercase().replace('ſ', "s");
        if lower.starts_with("$env:")
            || lower.starts_with("$global:")
            || lower.starts_with("$local:")
            || lower.starts_with("$script:")
        {
            return true;
        }
        {
            let chars: Vec<char> = statement.chars().collect();
            if !chars.is_empty() && chars[0] == '$' {
                let mut idx = 1;
                if idx < chars.len() && (chars[idx].is_ascii_alphabetic() || chars[idx] == '_') {
                    idx += 1;
                    while idx < chars.len()
                        && (chars[idx].is_ascii_alphanumeric() || chars[idx] == '_')
                    {
                        idx += 1;
                    }
                    let mut space_count = 0;
                    while idx < chars.len() && is_js_space(chars[idx]) {
                        space_count += 1;
                        idx += 1;
                    }
                    if space_count >= 1 && idx < chars.len() && chars[idx] == '=' {
                        return true;
                    }
                }
            }
        }
        let first_word = statement
            .split(|c: char| is_js_space(c))
            .next()
            .unwrap_or("")
            .split(['/', '\\'])
            .next_back()
            .unwrap_or("")
            .to_owned();
        let first_word = first_word.trim_matches(['"', '\'', '`']);
        if is_power_shell_cmdlet(first_word) {
            return true;
        }
        rest = split.remaining_command;
    }
    false
}

pub fn command_highlight_language(command: &str) -> CommandHighlightLanguage {
    let trimmed = js_trim(command);
    if trimmed.is_empty() {
        return CommandHighlightLanguage::Shellscript;
    }
    let token = first_token_for_highlight(trimmed);
    let base = after_last_slash(&token);
    let lower = base.to_lowercase();
    let no_exe = strip_exe_cs_lowered(&lower);
    if !no_exe.is_empty() && POWERSHELL_PROGRAMS.contains(&no_exe) {
        return CommandHighlightLanguage::Powershell;
    }
    if is_powershell_script(trimmed) {
        return CommandHighlightLanguage::Powershell;
    }
    let _parts: Vec<&str> = trimmed
        .split(|c| c == ';' || (c == '&' && trimmed.contains("&&")))
        .collect();
    for part in trimmed.split(';') {
        let t = js_trim(part);
        if t.is_empty() {
            continue;
        }
        let first = t.split_whitespace().next().unwrap_or("");
        let b = after_last_slash(first);
        let l = b.to_lowercase();
        let ne = strip_exe_cs_lowered(&l);
        if is_power_shell_cmdlet(ne) || is_power_shell_cmdlet(b) {
            return CommandHighlightLanguage::Powershell;
        }
    }
    for part in trimmed.split("&&") {
        let t = js_trim(part);
        if t.is_empty() {
            continue;
        }
        let first = t.split_whitespace().next().unwrap_or("");
        let b = after_last_slash(first);
        if is_power_shell_cmdlet(b) {
            return CommandHighlightLanguage::Powershell;
        }
    }
    CommandHighlightLanguage::Shellscript
}

#[cfg(test)]
mod k42_tests {
    use super::*;

    #[test]
    fn display_text_table() {
        let cases: Vec<(&str, &str)> = vec![
            (
                "/bin/zsh -lc 'curl -H \"Authorization: Bearer [REDACTED_SECRET]\" https://example.com'",
                "curl -H \"Authorization: Bearer [REDACTED_SECRET]\" https://example.com",
            ),
            (
                "/bin/zsh -lc \"python3 -c 'token=[REDACTED_SECRET]\"apiToken\\\"]; print(token)'\"",
                "/bin/zsh -lc \"python3 -c 'token=[REDACTED_SECRET]\"apiToken\\\"]; print(token)'\"",
            ),
            (
                "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -Command \"Get-Date -Format 'yyyy-MM-dd HH:mm:ss'\"",
                "Get-Date -Format 'yyyy-MM-dd HH:mm:ss'",
            ),
            (
                "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -NoLogo -NoProfile -Command 'rg -n -F \"new Date()\" .'",
                "rg -n -F \"new Date()\" .",
            ),
            ("cmd.exe /c \"npm test\"", "npm test"),
            (
                "printf '\u{001b}[31mred\u{001b}[0m'",
                "printf '␛[31mred␛[0m'",
            ),
            ("zsh -lc 'printf \"\u{001b}[1m\"'", "printf \"␛[1m\""),
            ("printf 'a\\tb'\r\necho done", "printf 'a\\tb'\r\necho done"),
            ("bash -lc 'git status' extra", "bash -lc 'git status' extra"),
            ("bash -lc 'a' && b", "bash -lc 'a' && b"),
            ("  git status  ", "git status"),
            ("bash -lc '   '", "bash -lc '   '"),
            ("Bash.exe -c 'ls'", "Bash.exe -c 'ls'"),
            ("bash.EXE -c 'ls'", "ls"),
            ("CMD /C dir", "dir"),
            ("cmd /q /c dir", "dir"),
            ("cmd x /c dir", "cmd x /c dir"),
            ("pwsh -ExecutionPolicy Bypass -c 'ls'", "ls"),
            ("pwsh -Foo -c 'ls'", "pwsh -Foo -c 'ls'"),
            ("a\u{0000}b\u{007f}\u{001f}c\td\n", "a␀b␡␟c\td"),
            ("sh -c", "sh -c"),
            ("bash 'unterminated", "bash 'unterminated"),
        ];
        for (input, expected) in cases {
            assert_eq!(command_display_text(input), expected, "input {:?}", input);
        }
    }

    #[test]
    fn visible_chars() {
        assert_eq!(with_visible_control_characters("a\u{0000}b"), "a␀b");
        assert_eq!(with_visible_control_characters("\u{007f}"), "␡");
        assert_eq!(
            with_visible_control_characters("x\u{000b}y\u{000c}\u{000e}\u{001f}"),
            "x␋y␌␎␟"
        );
        assert_eq!(
            with_visible_control_characters("tab\tnl\ncr\r"),
            "tab\tnl\ncr\r"
        );
        assert_eq!(with_visible_control_characters("é😀"), "é😀");
    }

    #[test]
    fn highlight() {
        let ps = vec![
            "pwsh -c ls",
            "& 'C:\\pwsh.exe' x",
            "\"C:\\Windows\\powershell.exe\" -c x",
            "POWERSHELL.EXE x",
            "&ls",
            "& x",
            "Get-ChildItem .",
            "Get-Foo x",
            "ConvertTo-Json x",
            "$env:CI=1",
            "$ENV:X=1",
            "$x = 1",
            "$_x1   = 2",
            "ls; Get-Item x",
            "echo hi && $global:a = 1",
            "Get-Item",
            "Write-Host",
        ];
        for input in ps {
            assert_eq!(
                command_highlight_language(input).as_str(),
                "powershell",
                "input {:?}",
                input
            );
        }
        let sh = vec![
            "&",
            "get-childitem .",
            "Foo-Bar",
            "GetChild-Item",
            "$x=1",
            "git status",
            "",
            "Get-item",
            "Get-",
            "WRITE-Host",
            "Gett-Item",
        ];
        for input in sh {
            assert_eq!(
                command_highlight_language(input).as_str(),
                "shellscript",
                "input {:?}",
                input
            );
        }
    }
}
