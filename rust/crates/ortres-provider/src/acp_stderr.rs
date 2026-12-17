//! Bounded ACP stderr tails and secret redaction, ported from
//! `packages/provider-acp/src/server/stderr.ts`.

pub const ACP_STDERR_TAIL_MAX_CHARS: usize = 4_096;

fn js_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{000b}' | '\u{000c}' | '\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn is_word_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

fn has_word_boundary(text: &str, byte_pos: usize) -> bool {
    let previous_is_word = text[..byte_pos]
        .chars()
        .next_back()
        .is_some_and(is_word_char);
    let next_is_word = text[byte_pos..].chars().next().is_some_and(is_word_char);
    previous_is_word != next_is_word
}

fn starts_with_ascii_ci(text: &str, byte_pos: usize, literal: &str) -> bool {
    byte_pos
        .checked_add(literal.len())
        .and_then(|end| text.as_bytes().get(byte_pos..end))
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(literal.as_bytes()))
}

fn starts_with_exact(text: &str, byte_pos: usize, literal: &str) -> bool {
    text.get(byte_pos..)
        .is_some_and(|rest| rest.starts_with(literal))
}

fn contains_ascii_ci(haystack: &[u8], literal: &str) -> bool {
    let needle = literal.as_bytes();
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn run_end_until_space(text: &str, start: usize) -> usize {
    for (offset, character) in text[start..].char_indices() {
        if js_space(character) {
            return start + offset;
        }
    }
    text.len()
}

fn replace_global(
    text: &str,
    replacement: &str,
    matcher: impl Fn(&str, usize) -> Option<usize>,
) -> String {
    let mut output = String::with_capacity(text.len());
    let mut position = 0;
    while position < text.len() {
        if let Some(end) = matcher(text, position)
            && end > position
        {
            output.push_str(replacement);
            position = end;
            continue;
        }
        if let Some(character) = text[position..].chars().next() {
            output.push(character);
            position += character.len_utf8();
        } else {
            break;
        }
    }
    output
}

fn replace_all_literal(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return text.to_string();
    }
    let mut output = String::with_capacity(text.len());
    let mut position = 0;
    while let Some(relative) = text[position..].find(needle) {
        let index = position + relative;
        output.push_str(&text[position..index]);
        output.push_str(replacement);
        position = index + needle.len();
    }
    output.push_str(&text[position..]);
    output
}

fn pairing_url_match_end(text: &str, position: usize) -> Option<usize> {
    let scheme_end = if starts_with_ascii_ci(text, position, "https://") {
        position + "https://".len()
    } else if starts_with_ascii_ci(text, position, "http://") {
        position + "http://".len()
    } else {
        return None;
    };
    let run_end = run_end_until_space(text, scheme_end);
    if contains_ascii_ci(&text.as_bytes()[scheme_end..run_end], "/pair#") {
        Some(run_end)
    } else {
        None
    }
}

fn sign_in_url_match_end(text: &str, position: usize) -> Option<usize> {
    let scheme_end = if starts_with_ascii_ci(text, position, "https://") {
        position + "https://".len()
    } else if starts_with_ascii_ci(text, position, "http://") {
        position + "http://".len()
    } else {
        return None;
    };
    let host = "accounts.google.com";
    if !starts_with_ascii_ci(text, scheme_end, host) {
        return None;
    }
    Some(run_end_until_space(text, scheme_end + host.len()))
}

fn is_bearer_token_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | '+' | '=' | '/')
}

fn bearer_token_match_end(text: &str, position: usize) -> Option<usize> {
    if !has_word_boundary(text, position) || !starts_with_ascii_ci(text, position, "Bearer") {
        return None;
    }
    let mut after = position + "Bearer".len();
    let mut spaces = 0;
    while let Some(character) = text[after..].chars().next() {
        if js_space(character) {
            spaces += 1;
            after += character.len_utf8();
        } else {
            break;
        }
    }
    if spaces == 0 {
        return None;
    }
    let token_start = after;
    while let Some(character) = text[after..].chars().next() {
        if is_bearer_token_char(character) {
            after += character.len_utf8();
        } else {
            break;
        }
    }
    (after > token_start).then_some(after)
}

fn basic_auth_match_end(text: &str, position: usize) -> Option<usize> {
    if !has_word_boundary(text, position) || !starts_with_ascii_ci(text, position, "Authorization:")
    {
        return None;
    }
    let mut after = position + "Authorization:".len();
    while let Some(character) = text[after..].chars().next() {
        if js_space(character) {
            after += character.len_utf8();
        } else {
            break;
        }
    }
    if !starts_with_ascii_ci(text, after, "Basic") {
        return None;
    }
    after += "Basic".len();
    let mut spaces = 0;
    while let Some(character) = text[after..].chars().next() {
        if js_space(character) {
            spaces += 1;
            after += character.len_utf8();
        } else {
            break;
        }
    }
    if spaces == 0 {
        return None;
    }
    let token_start = after;
    while let Some(character) = text[after..].chars().next() {
        if !js_space(character) {
            after += character.len_utf8();
        } else {
            break;
        }
    }
    (after > token_start).then_some(after)
}

fn api_key_header_match_end(text: &str, position: usize) -> Option<usize> {
    if !has_word_boundary(text, position) || !starts_with_ascii_ci(text, position, "x-api-key:") {
        return None;
    }
    let mut after = position + "x-api-key:".len();
    while let Some(character) = text[after..].chars().next() {
        if js_space(character) {
            after += character.len_utf8();
        } else {
            break;
        }
    }
    let token_start = after;
    while let Some(character) = text[after..].chars().next() {
        if !js_space(character) {
            after += character.len_utf8();
        } else {
            break;
        }
    }
    (after > token_start).then_some(after)
}

fn is_sk_body_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_' || character == '-'
}

fn secret_sk_match_end(text: &str, position: usize) -> Option<usize> {
    if !starts_with_exact(text, position, "sk-") {
        return None;
    }
    let after_prefix = position + "sk-".len();
    let first = text.get(after_prefix..)?.chars().next()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    let run_start = after_prefix + first.len_utf8();
    let mut run_end = run_start;
    while let Some(character) = text.get(run_end..)?.chars().next() {
        if is_sk_body_char(character) {
            run_end += character.len_utf8();
        } else {
            break;
        }
    }
    let run_length = run_end - run_start;
    if run_length < 7 {
        return None;
    }
    let length = (7..=run_length)
        .rev()
        .find(|length| has_word_boundary(text, run_start + length))?;
    Some(run_start + length)
}

fn secret_ghp_match_end(text: &str, position: usize) -> Option<usize> {
    if !starts_with_exact(text, position, "ghp_") {
        return None;
    }
    let after_prefix = position + "ghp_".len();
    let mut run_end = after_prefix;
    while let Some(character) = text.get(run_end..)?.chars().next() {
        if character.is_ascii_alphanumeric() {
            run_end += character.len_utf8();
        } else {
            break;
        }
    }
    if run_end == after_prefix || !has_word_boundary(text, run_end) {
        return None;
    }
    Some(run_end)
}

fn secret_xox_match_end(text: &str, position: usize) -> Option<usize> {
    if !starts_with_exact(text, position, "xox") {
        return None;
    }
    let after_prefix = position + "xox".len();
    let letter = text.get(after_prefix..)?.chars().next()?;
    if !letter.is_ascii_alphabetic() {
        return None;
    }
    let after_letter = after_prefix + letter.len_utf8();
    if !starts_with_exact(text, after_letter, "-") {
        return None;
    }
    let run_start = after_letter + 1;
    let mut run_end = run_start;
    while let Some(character) = text.get(run_end..)?.chars().next() {
        if character.is_ascii_alphanumeric() || character == '-' {
            run_end += character.len_utf8();
        } else {
            break;
        }
    }
    let run_length = run_end - run_start;
    if run_length == 0 {
        return None;
    }
    let length = (1..=run_length)
        .rev()
        .find(|length| has_word_boundary(text, run_start + length))?;
    Some(run_start + length)
}

fn secret_token_match_end(text: &str, position: usize) -> Option<usize> {
    if !has_word_boundary(text, position) {
        return None;
    }
    if let Some(end) = secret_sk_match_end(text, position) {
        return Some(end);
    }
    if let Some(end) = secret_ghp_match_end(text, position) {
        return Some(end);
    }
    secret_xox_match_end(text, position)
}

/// `appendAcpStderrTail`: `current + chunk`, keeping only the last 4,096 UTF-16 code units.
pub fn append_acp_stderr_tail(current: &str, chunk: &str) -> String {
    let next = format!("{current}{chunk}");
    if next.encode_utf16().count() <= ACP_STDERR_TAIL_MAX_CHARS {
        return next;
    }
    let mut kept_reversed = Vec::new();
    let mut units = 0;
    let mut cut_inside_surrogate = false;
    for character in next.chars().rev() {
        let width = character.len_utf16();
        if units + width > ACP_STDERR_TAIL_MAX_CHARS {
            cut_inside_surrogate = units < ACP_STDERR_TAIL_MAX_CHARS;
            break;
        }
        units += width;
        kept_reversed.push(character);
    }
    kept_reversed.reverse();
    let mut tail = String::new();
    if cut_inside_surrogate {
        tail.push('\u{fffd}');
    }
    tail.extend(kept_reversed);
    tail
}

/// `sanitizeAcpStderrExcerpt(text, homeDirectory, environment)`.
/// `env_home` / `env_userprofile` are the `HOME` / `USERPROFILE` variables (`None` when unset);
/// the caller reads them, this function does not touch the real environment.
pub fn sanitize_acp_stderr_excerpt(
    text: &str,
    home_directory: &str,
    env_home: Option<&str>,
    env_userprofile: Option<&str>,
) -> String {
    let mut result = text.replace('\0', "");
    let candidates = [env_home, env_userprofile, Some(home_directory)];
    let mut homes: Vec<&str> = Vec::new();
    for candidate in candidates {
        if let Some(home) = candidate
            && home.encode_utf16().count() > 1
            && !homes.contains(&home)
        {
            homes.push(home);
        }
    }
    for home in homes {
        result = replace_all_literal(&result, home, "~");
    }
    result = replace_global(&result, "[pairing-url]", pairing_url_match_end);
    result = replace_global(&result, "[sign-in-url]", sign_in_url_match_end);
    result = replace_global(&result, "Bearer [redacted]", bearer_token_match_end);
    result = replace_global(
        &result,
        "Authorization: Basic [redacted]",
        basic_auth_match_end,
    );
    result = replace_global(&result, "x-api-key: [redacted]", api_key_header_match_end);
    result = replace_global(&result, "[redacted]", secret_token_match_end);
    result.trim_matches(js_space).to_string()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn sanitize(
        text: &str,
        home_directory: &str,
        env_home: Option<&str>,
        env_userprofile: Option<&str>,
    ) -> String {
        sanitize_acp_stderr_excerpt(text, home_directory, env_home, env_userprofile)
    }

    #[test]
    fn redacts_home_paths_pairing_urls_sign_in_urls_bearer_tokens_and_keys() {
        let text = "Invalid project config at /Users/ada/.cursor/cli.json\nAuthorization: Bearer secret-token-value\nSign in: https://accounts.google.com/o/oauth2/v2/auth?state=oauth-state-value\nVisit http://localhost:5733/pair#token=ABCDEF for pairing\nkey=sk-abcdefghijklmnopqrstuv";
        assert_eq!(
            sanitize(text, "/home/server", Some("/Users/ada"), None),
            "Invalid project config at ~/.cursor/cli.json\nAuthorization: Bearer [redacted]\nSign in: [sign-in-url]\nVisit [pairing-url] for pairing\nkey=[redacted]"
        );
    }

    #[test]
    fn redacts_hyphenated_openai_project_keys_and_header_credentials() {
        let text = "openai=sk-proj-abcdefghijklmnopqrstuvwxyz012345\nsvc=sk-svcacct-abcdefghijklmnopqrstuvwxyz012345\nanthropic=sk-ant-api03-abcdefghijklmnopqrstuvwxyz012345\nAuthorization: Basic dXNlcjpwYXNz\nx-api-key: ant-api-key-value";
        assert_eq!(
            sanitize(text, "/Users/ada", None, None),
            "openai=[redacted]\nsvc=[redacted]\nanthropic=[redacted]\nAuthorization: Basic [redacted]\nx-api-key: [redacted]"
        );
    }

    #[test]
    fn redacts_the_whole_key_when_its_body_contains_underscores() {
        let text = "anthropic=sk-ant-api03-AbCdEf_GhIjKlMnOpQr-StUvWx_yz0123456789-AA\nopenai=sk-proj-AbCdEfGhIj_KlMnOpQrStUv-WxYz_0123456789";
        assert_eq!(
            sanitize(text, "/Users/ada", None, None),
            "anthropic=[redacted]\nopenai=[redacted]"
        );
    }

    #[test]
    fn handles_redaction_edge_cases() {
        assert_eq!(
            sanitize(
                "  a\u{0}b C:\\Users\\me\\x /root/y  ",
                "C:\\Users\\me",
                Some("/"),
                Some("/root")
            ),
            "ab ~\\x ~/y"
        );
        let cases: &[(&str, &str)] = &[
            ("HTTPS://host/a/PAIR#x/pair#y tail", "[pairing-url] tail"),
            ("see https://h/pair#", "see [pairing-url]"),
            ("http://a/b http://c/pair#d", "http://a/b [pairing-url]"),
            ("x https://accounts.GOOGLE.com/x?y z", "x [sign-in-url] z"),
            (
                "xBearer abc bearer  t0k.en+/= end",
                "xBearer abc Bearer [redacted] end",
            ),
            (
                "authorization:basic   abc def",
                "Authorization: Basic [redacted] def",
            ),
            (
                "X-API-KEY:k1 x-api-key: ",
                "x-api-key: [redacted] x-api-key:",
            ),
            (
                "sk-abcdefg- sk-abcdefgh- sk-abcdefgh-x _sk-abcdefghij ask-abcdefghij",
                "sk-abcdefg- [redacted]- [redacted] _sk-abcdefghij ask-abcdefghij",
            ),
            (
                "ghp_abc123 ghp_abc_def ghp_ xoxb-12-ab- xoxb- xoxB-1",
                "[redacted] ghp_abc_def ghp_ [redacted]- xoxb- [redacted]",
            ),
            ("SK-ABCDEFGHIJ Ghp_x", "SK-ABCDEFGHIJ Ghp_x"),
        ];
        for (input, expected) in cases {
            assert_eq!(sanitize(input, "/zz", None, None), *expected);
        }
        assert_eq!(
            sanitize("ab/home/a/home/ab", "/home/a", Some("/home/a/home"), None),
            "ab~/ab"
        );
    }

    #[test]
    fn appends_tails_bounded_by_utf16_code_units() {
        let tail = append_acp_stderr_tail(&"a".repeat(4000), &"b".repeat(100));
        assert_eq!(tail.len(), 4096);
        assert_eq!(tail.chars().count(), 4096);
        assert_eq!(tail, format!("{}{}", "a".repeat(3996), "b".repeat(100)));
        assert_eq!(append_acp_stderr_tail("abc", "def"), "abcdef");
        assert_eq!(
            append_acp_stderr_tail("😀", &"b".repeat(4095)),
            format!("\u{fffd}{}", "b".repeat(4095))
        );
    }
}
