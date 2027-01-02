//! Clone URL parsing, protocol rewriting and repository paths, ported from
//! `packages/shared/src/cloneUrl.ts`.

use ortres_paths::is_windows_drive_path;

use crate::git_remote::canonical_git_remote_host;
use crate::js_text::{is_js_space, js_trim};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloneProtocol {
    Ssh,
    Https,
}

struct ParsedCloneUrl {
    protocol: CloneProtocol,
    host: String,
    path: String,
    custom_port: bool,
    scp: bool,
}

fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn has_no_line_terminator(text: &str) -> bool {
    !text.chars().any(is_line_terminator)
}

fn starts_with_ascii_ci(text: &str, prefix: &str) -> bool {
    text.as_bytes()
        .get(..prefix.len())
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn parse_bracket_host(text: &str, start: usize) -> Option<usize> {
    if !text.get(start..).is_some_and(|rest| rest.starts_with('[')) {
        return None;
    }
    let inner_start = start + 1;
    let mut saw_char = false;
    for (offset, character) in text[inner_start..].char_indices() {
        let position = inner_start + offset;
        if character == ']' {
            return saw_char.then_some(position + 1);
        }
        if character == '@' || character == '/' || is_js_space(character) {
            return None;
        }
        saw_char = true;
    }
    None
}

fn parse_scheme_unbracketed_host(text: &str, start: usize) -> Option<usize> {
    let mut cursor = start;
    let mut saw_char = false;
    for (offset, character) in text[start..].char_indices() {
        if character == '@' || character == ':' || character == '/' || is_js_space(character) {
            break;
        }
        saw_char = true;
        cursor = start + offset + character.len_utf8();
    }
    saw_char.then_some(cursor)
}

fn parse_scp_unbracketed_host(text: &str, start: usize) -> Option<usize> {
    let mut cursor = start;
    let mut saw_char = false;
    for (offset, character) in text[start..].char_indices() {
        if matches!(character, ':' | '/' | '[' | ']') || is_js_space(character) {
            break;
        }
        saw_char = true;
        cursor = start + offset + character.len_utf8();
    }
    saw_char.then_some(cursor)
}

fn parse_scheme_tail(rest: &str, host_end: usize) -> Option<(String, bool)> {
    let bytes = rest.as_bytes();
    let mut cursor = host_end;
    let mut custom_port = false;
    if bytes.get(cursor) == Some(&b':') {
        let mut digits_end = cursor + 1;
        while digits_end < bytes.len() && bytes[digits_end].is_ascii_digit() {
            digits_end += 1;
        }
        if digits_end > cursor + 1 {
            custom_port = true;
            cursor = digits_end;
        }
    }
    if bytes.get(cursor) != Some(&b'/') {
        return None;
    }
    let path = &rest[cursor + 1..];
    if path.is_empty() || !has_no_line_terminator(path) {
        return None;
    }
    Some((path.to_string(), custom_port))
}

fn parse_scheme_url(
    trimmed: &str,
    scheme: &str,
    protocol: CloneProtocol,
) -> Option<ParsedCloneUrl> {
    let rest = trimmed.strip_prefix(scheme)?;
    let run_end = rest
        .find(|character| character == '/' || is_js_space(character))
        .unwrap_or(rest.len());
    let run = &rest[..run_end];
    let host_start = match run.rfind('@') {
        Some(at) => at + 1,
        None => 0,
    };
    let mut candidates: Vec<usize> = Vec::new();
    if rest
        .get(host_start..)
        .is_some_and(|value| value.starts_with('['))
        && let Some(end) = parse_bracket_host(rest, host_start)
    {
        candidates.push(end);
    }
    if let Some(end) = parse_scheme_unbracketed_host(rest, host_start)
        && !candidates.contains(&end)
    {
        candidates.push(end);
    }
    for host_end in candidates {
        if let Some((path, custom_port)) = parse_scheme_tail(rest, host_end) {
            return Some(ParsedCloneUrl {
                protocol,
                host: rest[host_start..host_end].to_string(),
                path,
                custom_port,
                scp: false,
            });
        }
    }
    None
}

fn parse_scp_host_path(text: &str, host_start: usize) -> Option<(String, String)> {
    if host_start >= text.len() {
        return None;
    }
    let host_end = if text.as_bytes().get(host_start) == Some(&b'[') {
        parse_bracket_host(text, host_start)?
    } else {
        parse_scp_unbracketed_host(text, host_start)?
    };
    if text.as_bytes().get(host_end) != Some(&b':') {
        return None;
    }
    let after_colon = host_end + 1;
    if text.as_bytes().get(after_colon) == Some(&b'/') {
        return None;
    }
    let path = &text[after_colon..];
    if path.is_empty() || !has_no_line_terminator(path) {
        return None;
    }
    Some((text[host_start..host_end].to_string(), path.to_string()))
}

fn parse_scp_like_url(trimmed: &str) -> Option<(String, String)> {
    if let Some(user_end) = trimmed.find('@')
        && user_end >= 1
        && !trimmed[..user_end]
            .chars()
            .any(|character| character == '/' || is_js_space(character))
        && let Some(result) = parse_scp_host_path(trimmed, user_end + 1)
    {
        return Some(result);
    }
    parse_scp_host_path(trimmed, 0)
}

fn parse_clone_url(url: &str) -> Option<ParsedCloneUrl> {
    let trimmed = js_trim(url);
    if let Some(parsed) = parse_scheme_url(trimmed, "ssh://", CloneProtocol::Ssh) {
        return Some(parsed);
    }
    if let Some(parsed) = parse_scheme_url(trimmed, "http://", CloneProtocol::Https) {
        return Some(parsed);
    }
    if let Some(parsed) = parse_scheme_url(trimmed, "https://", CloneProtocol::Https) {
        return Some(parsed);
    }
    parse_scp_like_url(trimmed).map(|(host, path)| ParsedCloneUrl {
        protocol: CloneProtocol::Ssh,
        host,
        path,
        custom_port: false,
        scp: true,
    })
}

fn remove_query(text: String) -> String {
    let Some(question) = text.find('?') else {
        return text;
    };
    let after_question = &text[question + 1..];
    let end = match after_question.find('#') {
        Some(offset) => question + 1 + offset,
        None => text.len(),
    };
    let mut output = String::with_capacity(text.len());
    output.push_str(&text[..question]);
    output.push_str(&text[end..]);
    output
}

pub fn without_remote_url_credentials(url: &str) -> String {
    let scheme_len = if starts_with_ascii_ci(url, "https://") {
        "https://".len()
    } else if starts_with_ascii_ci(url, "http://") {
        "http://".len()
    } else {
        return url.to_string();
    };
    let rest = &url[scheme_len..];
    let run_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let run = &rest[..run_end];
    match run.rfind('@') {
        Some(at) => {
            let mut stripped = String::with_capacity(url.len() - at - 1);
            stripped.push_str(&url[..scheme_len]);
            stripped.push_str(&rest[at + 1..]);
            remove_query(stripped)
        }
        None => remove_query(url.to_string()),
    }
}

/// `SCP_LIKE_URL.test(url)` on the url **as given** (not trimmed).
pub fn is_scp_like_clone_url(url: &str) -> bool {
    parse_scp_like_url(url).is_some()
}

pub fn clone_url_protocol(url: &str) -> Option<CloneProtocol> {
    parse_clone_url(url).map(|parsed| parsed.protocol)
}

fn decode_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut position = 0;
    while position < bytes.len() {
        if bytes[position] == b'%' {
            let mut raw = Vec::new();
            while position < bytes.len() && bytes[position] == b'%' {
                if position + 2 >= bytes.len() {
                    return None;
                }
                let high = decode_hex(bytes[position + 1])?;
                let low = decode_hex(bytes[position + 2])?;
                raw.push((high << 4) | low);
                position += 3;
            }
            let decoded = std::str::from_utf8(&raw).ok()?;
            output.push_str(decoded);
        } else {
            let character = text[position..].chars().next()?;
            output.push(character);
            position += character.len_utf8();
        }
    }
    Some(output)
}

fn is_uri_component_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
}

fn encode_uri_component(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(text.len());
    for byte in text.bytes() {
        if is_uri_component_unreserved(byte) {
            output.push(char::from(byte));
        } else {
            output.push('%');
            output.push(char::from(HEX[usize::from(byte >> 4)]));
            output.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    output
}

fn parse_azure_ssh_path(path: &str) -> Option<(&str, &str, &str)> {
    let mut parts = path.split('/');
    if parts.next()? != "v3" {
        return None;
    }
    let first = parts.next()?;
    let second = parts.next()?;
    let third = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    for part in [first, second, third] {
        if part.is_empty() || part.chars().any(|character| matches!(character, '?' | '#')) {
            return None;
        }
    }
    Some((first, second, third))
}

fn parse_azure_https_path(path: &str) -> Option<(&str, &str, &str)> {
    let mut parts = path.split('/');
    let first = parts.next()?;
    let second = parts.next()?;
    if parts.next()? != "_git" {
        return None;
    }
    let third = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    for part in [first, second, third] {
        if part.is_empty() || part.chars().any(|character| matches!(character, '?' | '#')) {
            return None;
        }
    }
    Some((first, second, third))
}

fn is_bitbucket_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "bitbucket.org" | "ssh.bitbucket.org" | "altssh.bitbucket.org"
    )
}

pub fn clone_url_for_protocol(url: &str, protocol: CloneProtocol) -> Option<String> {
    let parsed = parse_clone_url(url)?;
    if parsed.protocol == protocol {
        return Some(js_trim(url).to_string());
    }
    if parsed.custom_port {
        return None;
    }
    if parsed.protocol == CloneProtocol::Ssh && parsed.host.to_lowercase() == "ssh.dev.azure.com" {
        let (first, second, third) = parse_azure_ssh_path(&parsed.path)?;
        return Some(format!(
            "https://dev.azure.com/{first}/{second}/_git/{third}"
        ));
    }
    if parsed.protocol == CloneProtocol::Https && parsed.host.to_lowercase() == "dev.azure.com" {
        let (first, second, third) = parse_azure_https_path(&parsed.path)?;
        return Some(format!("git@ssh.dev.azure.com:v3/{first}/{second}/{third}"));
    }
    let host = if is_bitbucket_host(&parsed.host) {
        if protocol == CloneProtocol::Ssh {
            "ssh.bitbucket.org".to_string()
        } else {
            "bitbucket.org".to_string()
        }
    } else if protocol == CloneProtocol::Https {
        match canonical_git_remote_host(&parsed.host) {
            "github.com" | "gitlab.com" => canonical_git_remote_host(&parsed.host).to_string(),
            _ => parsed.host.clone(),
        }
    } else {
        parsed.host.clone()
    };
    if protocol == CloneProtocol::Ssh {
        let path = decode_uri_component(&parsed.path)?;
        return Some(format!("git@{host}:{path}"));
    }
    let path = if parsed.scp {
        parsed
            .path
            .split('/')
            .map(encode_uri_component)
            .collect::<Vec<_>>()
            .join("/")
    } else {
        parsed.path.clone()
    };
    Some(format!("https://{host}/{path}"))
}

fn is_unsafe_segment(segment: &str) -> bool {
    if segment == "." || segment == ".." {
        return true;
    }
    if segment.ends_with(' ') || segment.ends_with('.') {
        return true;
    }
    segment.chars().any(|character| {
        matches!(character, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || character.is_control()
    })
}

fn ascii_ci_prefix_len(text: &str, prefix: &str) -> Option<usize> {
    text.as_bytes()
        .get(..prefix.len())
        .filter(|candidate| candidate.eq_ignore_ascii_case(prefix.as_bytes()))
        .map(|_| prefix.len())
}

fn is_device_suffix(rest: &str) -> bool {
    let rest = rest.trim_start_matches(' ');
    rest.is_empty() || rest.starts_with('.')
}

fn is_windows_device_name(segment: &str) -> bool {
    const NAMES: [&str; 6] = ["con", "prn", "aux", "nul", "conin$", "conout$"];
    for name in NAMES {
        if let Some(length) = ascii_ci_prefix_len(segment, name)
            && is_device_suffix(&segment[length..])
        {
            return true;
        }
    }
    for name in ["com", "lpt"] {
        if let Some(length) = ascii_ci_prefix_len(segment, name) {
            let rest = &segment[length..];
            if let Some(character) = rest.chars().next()
                && matches!(character, '0'..='9' | '\u{00b9}' | '\u{00b2}' | '\u{00b3}')
                && is_device_suffix(&rest[character.len_utf8()..])
            {
                return true;
            }
        }
    }
    false
}

pub fn clone_url_repository_path(url: &str) -> Option<String> {
    if is_windows_drive_path(js_trim(url)) {
        return None;
    }
    let parsed = parse_clone_url(url)?;
    let cut_path = if parsed.scp {
        match parsed.path.find('?') {
            Some(index) => &parsed.path[..index],
            None => parsed.path.as_str(),
        }
    } else {
        match parsed.path.find(['?', '#']) {
            Some(index) => &parsed.path[..index],
            None => parsed.path.as_str(),
        }
    };
    let repository_path = if parsed.scp {
        cut_path.to_string()
    } else {
        decode_uri_component(cut_path)?
    };
    let mut segments: Vec<String> = vec![parsed.host];
    for piece in repository_path.split('/') {
        if !piece.is_empty() {
            segments.push(piece.to_string());
        }
    }
    if let Some(last) = segments.last_mut()
        && last.ends_with(".git")
    {
        let new_len = last.len() - ".git".len();
        last.truncate(new_len);
    }
    if segments.len() < 2 {
        return None;
    }
    for segment in &segments {
        if segment.is_empty() || is_unsafe_segment(segment) || is_windows_device_name(segment) {
            return None;
        }
    }
    Some(segments.join("/"))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    type Case = (
        &'static str,
        bool,
        Option<CloneProtocol>,
        Option<&'static str>,
        Option<&'static str>,
        Option<&'static str>,
    );

    #[test]
    fn parses_rewrites_and_maps_clone_urls() {
        let cases: &[Case] = &[
            (
                "git@github.com:owner/repo.git",
                true,
                Some(CloneProtocol::Ssh),
                Some("git@github.com:owner/repo.git"),
                Some("https://github.com/owner/repo.git"),
                Some("github.com/owner/repo"),
            ),
            (
                "https://github.com/owner/repo.git",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:owner/repo.git"),
                Some("https://github.com/owner/repo.git"),
                Some("github.com/owner/repo"),
            ),
            (
                "ssh://git@github.com/owner/repo.git",
                false,
                Some(CloneProtocol::Ssh),
                Some("ssh://git@github.com/owner/repo.git"),
                Some("https://github.com/owner/repo.git"),
                Some("github.com/owner/repo"),
            ),
            (
                "ssh://git@host:2222/owner/repo.git",
                false,
                Some(CloneProtocol::Ssh),
                Some("ssh://git@host:2222/owner/repo.git"),
                None,
                Some("host/owner/repo"),
            ),
            (
                "https://host:8443/owner/repo",
                false,
                Some(CloneProtocol::Https),
                None,
                Some("https://host:8443/owner/repo"),
                Some("host/owner/repo"),
            ),
            (
                "http://user:pw@github.com/o/r.git?x=1#frag",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:o/r.git?x=1#frag"),
                Some("http://user:pw@github.com/o/r.git?x=1#frag"),
                Some("github.com/o/r"),
            ),
            (
                "git@ssh.dev.azure.com:v3/org/proj/repo",
                true,
                Some(CloneProtocol::Ssh),
                Some("git@ssh.dev.azure.com:v3/org/proj/repo"),
                Some("https://dev.azure.com/org/proj/_git/repo"),
                Some("ssh.dev.azure.com/v3/org/proj/repo"),
            ),
            (
                "https://dev.azure.com/org/proj/_git/repo",
                false,
                Some(CloneProtocol::Https),
                Some("git@ssh.dev.azure.com:v3/org/proj/repo"),
                Some("https://dev.azure.com/org/proj/_git/repo"),
                Some("dev.azure.com/org/proj/_git/repo"),
            ),
            (
                "https://dev.azure.com/org/proj/repo",
                false,
                Some(CloneProtocol::Https),
                None,
                Some("https://dev.azure.com/org/proj/repo"),
                Some("dev.azure.com/org/proj/repo"),
            ),
            (
                "git@bitbucket.org:team/repo.git",
                true,
                Some(CloneProtocol::Ssh),
                Some("git@bitbucket.org:team/repo.git"),
                Some("https://bitbucket.org/team/repo.git"),
                Some("bitbucket.org/team/repo"),
            ),
            (
                "https://bitbucket.org/team/repo.git",
                false,
                Some(CloneProtocol::Https),
                Some("git@ssh.bitbucket.org:team/repo.git"),
                Some("https://bitbucket.org/team/repo.git"),
                Some("bitbucket.org/team/repo"),
            ),
            (
                "git@altssh.bitbucket.org:team/repo.git",
                true,
                Some(CloneProtocol::Ssh),
                Some("git@altssh.bitbucket.org:team/repo.git"),
                Some("https://bitbucket.org/team/repo.git"),
                Some("altssh.bitbucket.org/team/repo"),
            ),
            (
                "git@github.com:owner/my repo.git",
                true,
                Some(CloneProtocol::Ssh),
                Some("git@github.com:owner/my repo.git"),
                Some("https://github.com/owner/my%20repo.git"),
                Some("github.com/owner/my repo"),
            ),
            (
                "https://github.com/owner/my%20repo.git",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:owner/my repo.git"),
                Some("https://github.com/owner/my%20repo.git"),
                Some("github.com/owner/my repo"),
            ),
            (
                "https://github.com/owner/bad%zz.git",
                false,
                Some(CloneProtocol::Https),
                None,
                Some("https://github.com/owner/bad%zz.git"),
                None,
            ),
            (
                "C:\\repos\\x",
                true,
                Some(CloneProtocol::Ssh),
                Some("C:\\repos\\x"),
                Some("https://C/%5Crepos%5Cx"),
                None,
            ),
            ("C:/repos/x", false, None, None, None, None),
            ("/local/path", false, None, None, None, None),
            ("file:///tmp/x", false, None, None, None, None),
            (
                "github.com:owner/repo",
                true,
                Some(CloneProtocol::Ssh),
                Some("github.com:owner/repo"),
                Some("https://github.com/owner/repo"),
                Some("github.com/owner/repo"),
            ),
            (
                "[::1]:owner/repo",
                true,
                Some(CloneProtocol::Ssh),
                Some("[::1]:owner/repo"),
                Some("https://[::1]/owner/repo"),
                None,
            ),
            (
                "ssh://[::1]/owner/repo",
                false,
                Some(CloneProtocol::Ssh),
                Some("ssh://[::1]/owner/repo"),
                Some("https://[::1]/owner/repo"),
                None,
            ),
            (
                "  git@github.com:owner/repo.git  ",
                false,
                Some(CloneProtocol::Ssh),
                Some("git@github.com:owner/repo.git"),
                Some("https://github.com/owner/repo.git"),
                Some("github.com/owner/repo"),
            ),
            ("git@github.com:/abs/path", false, None, None, None, None),
            ("https://github.com/", false, None, None, None, None),
            (
                "https://github.com/owner/../repo",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:owner/../repo"),
                Some("https://github.com/owner/../repo"),
                None,
            ),
            (
                "https://github.com/owner/con.git",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:owner/con.git"),
                Some("https://github.com/owner/con.git"),
                None,
            ),
            (
                "https://github.com/owner/COM1.txt",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:owner/COM1.txt"),
                Some("https://github.com/owner/COM1.txt"),
                None,
            ),
            (
                "https://github.com/owner/lpt\u{00b9}",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:owner/lpt\u{00b9}"),
                Some("https://github.com/owner/lpt\u{00b9}"),
                None,
            ),
            (
                "https://github.com/owner/repo%3Fx",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:owner/repo?x"),
                Some("https://github.com/owner/repo%3Fx"),
                None,
            ),
            (
                "git@github.com:owner/repo?x",
                true,
                Some(CloneProtocol::Ssh),
                Some("git@github.com:owner/repo?x"),
                Some("https://github.com/owner/repo%3Fx"),
                Some("github.com/owner/repo"),
            ),
            (
                "https://github.com/owner/trailing.",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:owner/trailing."),
                Some("https://github.com/owner/trailing."),
                None,
            ),
            (
                "https://github.com/owner/ok%2Fslash",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:owner/ok/slash"),
                Some("https://github.com/owner/ok%2Fslash"),
                Some("github.com/owner/ok/slash"),
            ),
            (
                "https://github.com/owner/a%3Ab",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:owner/a:b"),
                Some("https://github.com/owner/a%3Ab"),
                None,
            ),
            (
                "git@github.com:owner/\u{00e4}/\u{00e9}",
                true,
                Some(CloneProtocol::Ssh),
                Some("git@github.com:owner/\u{00e4}/\u{00e9}"),
                Some("https://github.com/owner/%C3%A4/%C3%A9"),
                Some("github.com/owner/\u{00e4}/\u{00e9}"),
            ),
            (
                "https://github.com/o/r#frag",
                false,
                Some(CloneProtocol::Https),
                Some("git@github.com:o/r#frag"),
                Some("https://github.com/o/r#frag"),
                Some("github.com/o/r"),
            ),
            (
                "git@host:owner/x.git.git",
                true,
                Some(CloneProtocol::Ssh),
                Some("git@host:owner/x.git.git"),
                Some("https://host/owner/x.git.git"),
                Some("host/owner/x.git"),
            ),
        ];
        for (url, scp, protocol, to_ssh, to_https, repo_path) in cases {
            assert_eq!(is_scp_like_clone_url(url), *scp, "scp {url}");
            assert_eq!(clone_url_protocol(url), *protocol, "protocol {url}");
            assert_eq!(
                clone_url_for_protocol(url, CloneProtocol::Ssh).as_deref(),
                *to_ssh,
                "to ssh {url}"
            );
            assert_eq!(
                clone_url_for_protocol(url, CloneProtocol::Https).as_deref(),
                *to_https,
                "to https {url}"
            );
            assert_eq!(
                clone_url_repository_path(url).as_deref(),
                *repo_path,
                "repo path {url}"
            );
        }
    }

    #[test]
    fn removes_credentials_from_http_remote_urls() {
        assert_eq!(
            without_remote_url_credentials(
                "https://user:token@github.com/o/r.git?access_token=x#keep"
            ),
            "https://github.com/o/r.git#keep"
        );
        assert_eq!(
            without_remote_url_credentials("HTTP://a@b@host/path?q"),
            "HTTP://host/path"
        );
        assert_eq!(
            without_remote_url_credentials("git@github.com:o/r.git?x"),
            "git@github.com:o/r.git?x"
        );
        assert_eq!(
            without_remote_url_credentials("https://github.com/o/r"),
            "https://github.com/o/r"
        );
        assert_eq!(
            without_remote_url_credentials("ssh://user@host/x?y"),
            "ssh://user@host/x?y"
        );
    }

    #[test]
    fn handles_credentials_ipv6_azure_bitbucket_and_custom_ports() {
        assert_eq!(
            clone_url_for_protocol(
                "https://user:pa@rt@dev.azure.com/org/Project%20One/_git/repo%40name",
                CloneProtocol::Ssh
            )
            .as_deref(),
            Some("git@ssh.dev.azure.com:v3/org/Project%20One/repo%40name")
        );
        assert_eq!(
            clone_url_for_protocol(
                "ssh://user:pa@rt@ssh.dev.azure.com/v3/org/Project%20One/repo%40name",
                CloneProtocol::Https
            )
            .as_deref(),
            Some("https://dev.azure.com/org/Project%20One/_git/repo%40name")
        );
        assert_eq!(clone_url_protocol("https://user:pa@rt@/org/repo"), None);
        assert_eq!(
            clone_url_for_protocol("ssh://user:pa@rt@/org/repo", CloneProtocol::Ssh),
            None
        );
        assert_eq!(
            clone_url_for_protocol(
                "git@ssh.dev.azure.com:v3/Fabrikam?token/Project1/fab_repo",
                CloneProtocol::Https
            ),
            None
        );
        assert_eq!(
            clone_url_for_protocol(
                "https://dev.azure.com/Fabrikam/Project1/_git/fab_repo#main",
                CloneProtocol::Ssh
            ),
            None
        );
        assert_eq!(
            clone_url_for_protocol(
                "https://user:pa@rt@github.com/org/repo@branch.git",
                CloneProtocol::Ssh
            )
            .as_deref(),
            Some("git@github.com:org/repo@branch.git")
        );
        assert_eq!(
            clone_url_for_protocol(
                "ssh://user:pa@rt@github.com/org/repo@branch.git",
                CloneProtocol::Https
            )
            .as_deref(),
            Some("https://github.com/org/repo@branch.git")
        );
        assert_eq!(
            clone_url_for_protocol(
                "https://bitbucket.org/workspace/repo.git",
                CloneProtocol::Ssh
            )
            .as_deref(),
            Some("git@ssh.bitbucket.org:workspace/repo.git")
        );
        assert_eq!(
            clone_url_for_protocol(
                "git@ssh.bitbucket.org:workspace/repo.git",
                CloneProtocol::Https
            )
            .as_deref(),
            Some("https://bitbucket.org/workspace/repo.git")
        );
        assert_eq!(
            clone_url_for_protocol("git@ssh.github.com:org/repo.git", CloneProtocol::Https)
                .as_deref(),
            Some("https://github.com/org/repo.git")
        );
        assert_eq!(
            clone_url_for_protocol(
                "ssh://git@altssh.gitlab.com/group/project.git",
                CloneProtocol::Https
            )
            .as_deref(),
            Some("https://gitlab.com/group/project.git")
        );
        for (url, expected) in [
            (
                "git@[2001:db8::1]:org/repo.git",
                "https://[2001:db8::1]/org/repo.git",
            ),
            (
                "[2001:db8::1]:org/repo.git",
                "https://[2001:db8::1]/org/repo.git",
            ),
            (
                "ssh://git@[2001:db8::1]/org/repo.git",
                "https://[2001:db8::1]/org/repo.git",
            ),
        ] {
            assert_eq!(
                clone_url_for_protocol(url, CloneProtocol::Https).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            clone_url_for_protocol("https://[2001:db8::1]/org/repo.git", CloneProtocol::Ssh)
                .as_deref(),
            Some("git@[2001:db8::1]:org/repo.git")
        );
        for (literal, encoded) in [
            ("my repo.git", "my%20repo.git"),
            ("repo%20name.git", "repo%2520name.git"),
            ("repo#1?.git", "repo%231%3F.git"),
        ] {
            let scp = format!("git@host.example:team/{literal}");
            let https = format!("https://host.example/team/{encoded}");
            assert_eq!(
                clone_url_for_protocol(&https, CloneProtocol::Ssh).as_deref(),
                Some(scp.as_str())
            );
            assert_eq!(
                clone_url_for_protocol(&scp, CloneProtocol::Https).as_deref(),
                Some(https.as_str())
            );
        }
    }

    #[test]
    fn decodes_and_encodes_uri_components() {
        assert_eq!(
            decode_uri_component("%E2%9C%93").as_deref(),
            Some("\u{2713}")
        );
        assert_eq!(decode_uri_component("a+b"), Some("a+b".to_string()));
        assert_eq!(decode_uri_component("%E2"), None);
        assert_eq!(decode_uri_component("%ZZ"), None);
        assert_eq!(decode_uri_component("100%"), None);
        assert_eq!(encode_uri_component("a b/c?\u{00e4}"), "a%20b%2Fc%3F%C3%A4");
    }

    #[test]
    fn rejects_windows_device_names_and_unsafe_segments() {
        for segment in [
            "CON",
            "nul.txt",
            "COM1",
            "LPT0",
            "com\u{00b9}",
            "CONIN$",
            "conout$",
            "aux .txt",
            "repo.",
            "repo ",
        ] {
            assert_eq!(
                clone_url_repository_path(&format!("https://github.com/{segment}/repo.git")),
                None
            );
            assert_eq!(
                clone_url_repository_path(&format!("https://{segment}/owner/repo.git")),
                None
            );
            assert_eq!(
                clone_url_repository_path(&format!("https://github.com/owner/{segment}.git")),
                None
            );
        }
        assert_eq!(
            clone_url_repository_path("https://forge.example/team/spec.git#readme").as_deref(),
            Some("forge.example/team/spec")
        );
        assert_eq!(
            clone_url_repository_path("git@forge.example:team#1/spec#2026.git").as_deref(),
            Some("forge.example/team#1/spec#2026")
        );
        for prefix in ["https://host.example/", "ssh://git@host.example/"] {
            assert_eq!(
                clone_url_repository_path(&format!(
                    "{prefix}Research%20Tools/r%C3%A9sum%C3%A9.git"
                ))
                .as_deref(),
                Some("host.example/Research Tools/r\u{00e9}sum\u{00e9}")
            );
            assert_eq!(
                clone_url_repository_path(&format!("{prefix}team/repo%2520name.git")).as_deref(),
                Some("host.example/team/repo%20name")
            );
            assert_eq!(
                clone_url_repository_path(&format!("{prefix}team/%2e%2e/repo.git")),
                None
            );
            assert_eq!(
                clone_url_repository_path(&format!("{prefix}team/repo%20.git")),
                None
            );
            assert_eq!(
                clone_url_repository_path(&format!("{prefix}team/bad%FF.git")),
                None
            );
        }
    }
}
