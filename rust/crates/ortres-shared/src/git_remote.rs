//! The host and repository path a git remote names, ported from `packages/shared/src/git.ts`
//! (`stripGitSuffix`, `canonicalPathSegment`, `canonicalRepositoryPath`, `lowerCaseRemote`,
//! `parseGitRemoteRepository`, `normalizeGitRemoteUrl`).
//!
//! URL remotes go through the WHATWG URL parser (the `url` crate), as the TypeScript does with
//! `new URL(...)`, so IDNA hosts, IPv6 hosts and path percent-encoding come out the same.

use url::Url;

use crate::js_text::{is_js_space, js_trim};

/// The host and repository path a remote names, both lower case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitRemoteRepository {
    pub host: String,
    pub path: String,
}

/// `path.replace(/\.git$/i, "")`
fn strip_git_suffix(path: &str) -> &str {
    let bytes = path.as_bytes();
    match bytes.len().checked_sub(4) {
        Some(start) if bytes[start..].eq_ignore_ascii_case(b".git") => &path[..start],
        _ => path,
    }
}

fn keep_git_suffix(path: &str) -> &str {
    path
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The byte an escape `%XX` at `position` names, or `None` where `decodeURIComponent` throws.
fn escaped_byte(bytes: &[u8], position: usize) -> Option<u8> {
    if bytes.get(position) != Some(&b'%') {
        return None;
    }
    let high = hex_value(*bytes.get(position + 1)?)?;
    let low = hex_value(*bytes.get(position + 2)?)?;
    Some((high << 4) | low)
}

/// `decodeURIComponent(text)`, or `None` where it throws a `URIError`: a malformed escape, or
/// escapes that do not spell one valid UTF-8 code point.
fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut position = 0;
    while position < bytes.len() {
        if bytes[position] != b'%' {
            let character = text[position..].chars().next()?;
            output.push(character);
            position += character.len_utf8();
            continue;
        }
        let lead = escaped_byte(bytes, position)?;
        position += 3;
        if lead & 0x80 == 0 {
            output.push(char::from(lead));
            continue;
        }
        let length = lead.leading_ones() as usize;
        if length == 1 || length > 4 {
            return None;
        }
        let mut sequence = vec![lead];
        for _ in 1..length {
            let continuation = escaped_byte(bytes, position)?;
            if continuation & 0xC0 != 0x80 {
                return None;
            }
            sequence.push(continuation);
            position += 3;
        }
        output.push_str(std::str::from_utf8(&sequence).ok()?);
    }
    Some(output)
}

/// `encodeURIComponent(text)`: everything but `A-Z a-z 0-9 - _ . ! ~ * ' ( )` as UTF-8 escapes.
fn encode_uri_component(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut output = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            output.push(char::from(byte));
        } else {
            output.push('%');
            output.push(char::from(HEX[usize::from(byte >> 4)]));
            output.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    output
}

fn canonical_path_segment(segment: &str) -> String {
    // Lowercase before encoding: lowercasing the escape `%C3%84` never reaches the `Ä` it names.
    match decode_uri_component(segment) {
        Some(decoded) => encode_uri_component(&decoded.to_lowercase()).to_lowercase(),
        None => segment.to_lowercase(),
    }
}

/// A repository path in one lower-case spelling. Remotes, browsers and agents escape a name
/// differently (`a%20(b)`, `a%20%28b%29`, `a (b)`), and keys built from them are compared as text.
pub fn canonical_repository_path(path: &str) -> String {
    path.split('/')
        .map(canonical_path_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn lower_case_remote(value: &str, drop_suffix: fn(&str) -> &str) -> String {
    drop_suffix(js_trim(value).trim_end_matches('/')).to_lowercase()
}

/// `/^(?:ssh|https?|git):\/\//i`
fn has_url_scheme(text: &str) -> bool {
    ["ssh://", "http://", "https://", "git://"]
        .iter()
        .any(|prefix| {
            text.as_bytes()
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix.as_bytes()))
        })
}

/// `/^[a-z]:/i`
fn starts_with_drive(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Where the path after the host starts, ignoring colons inside a bracketed IPv6 host.
fn host_colon(text: &str) -> Option<usize> {
    let mut bracketed = false;
    for (index, character) in text.char_indices() {
        match character {
            '[' if !bracketed => bracketed = true,
            ']' if bracketed => bracketed = false,
            ':' if !bracketed => return Some(index),
            _ => {}
        }
    }
    None
}

/// `scp` syntax: any user before the last `@` that precedes the host, as ssh reads it.
fn scp_host_and_path(text: &str) -> Option<(&str, &str)> {
    let colon = host_colon(text)?;
    for (at, _) in text[..colon].match_indices('@').rev() {
        if at > 0
            && let Some(parts) = scp_host_and_path_after_user(&text[at + 1..])
        {
            return Some(parts);
        }
    }
    scp_host_and_path_after_user(text)
}

fn scp_host_and_path_after_user(rest: &str) -> Option<(&str, &str)> {
    let (host, after_host) = if rest.starts_with('[') {
        let close = rest.find(']')?;
        let inner = &rest[1..close];
        if inner.is_empty()
            || !inner
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b':' || byte == b'.')
        {
            return None;
        }
        (&rest[..=close], &rest[close + 1..])
    } else {
        let end = rest
            .find(|character: char| {
                matches!(character, '@' | ':' | '/' | '\\' | '[' | ']') || is_js_space(character)
            })
            .unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        (&rest[..end], &rest[end..])
    };
    let after_colon = after_host.strip_prefix(':')?;
    // `[^/\s]+` cannot start with `/`, so `\/?` takes one when it is there.
    let path = after_colon.strip_prefix('/').unwrap_or(after_colon);
    let mut segments = 0usize;
    for segment in path.split('/') {
        if segment.is_empty() || segment.chars().any(is_js_space) {
            return None;
        }
        segments += 1;
    }
    (segments > 1).then_some((host, path))
}

/// GitHub and GitLab serve SSH on port 443 from these hosts; their web host is the canonical one.
pub fn canonical_git_remote_host(host: &str) -> &str {
    let base = host.strip_suffix(":443").unwrap_or(host);
    if base.eq_ignore_ascii_case("ssh.github.com") {
        "github.com"
    } else if base.eq_ignore_ascii_case("altssh.gitlab.com") {
        "gitlab.com"
    } else {
        host
    }
}

/// The host and repository path a remote names, lower case and without a port, or `None` for a
/// remote that names no host, such as a local path. Most hosts serve `name.git` as `name`, so the
/// path drops that suffix unless `keep_git_suffix` asks for the name as written.
pub fn parse_git_remote_repository(
    value: &str,
    keep_git_suffix: bool,
) -> Option<GitRemoteRepository> {
    let drop_suffix: fn(&str) -> &str = if keep_git_suffix {
        self::keep_git_suffix
    } else {
        strip_git_suffix
    };
    let normalized = lower_case_remote(value, drop_suffix);

    if has_url_scheme(&normalized) {
        // A remote the URL parser rejects names no repository.
        let url = Url::parse(&js_trim(value).to_lowercase()).ok()?;
        // Apply suffix policy to the path: `.git` may sit before a query or fragment.
        let path = drop_suffix(url.path().trim_end_matches('/'));
        let segments: Vec<&str> = path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();
        if let Some(host) = url.host_str().filter(|host| !host.is_empty())
            && segments.len() > 1
        {
            return Some(GitRemoteRepository {
                host: canonical_git_remote_host(host).to_owned(),
                path: canonical_repository_path(&segments.join("/")),
            });
        }
    }

    // A userless one-letter prefix is a Windows drive, not an SCP host.
    if starts_with_drive(&normalized) {
        return None;
    }
    let (scp_host, scp_path) = scp_host_and_path(&normalized)?;
    let path = canonical_repository_path(scp_path);
    if !scp_host.starts_with('[') {
        return Some(GitRemoteRepository {
            host: canonical_git_remote_host(scp_host).to_owned(),
            path,
        });
    }
    // Spell an IPv6 host as the URL branch does, so `[::1]:a/b` and `ssh://[::1]/a/b` share a key.
    let url = Url::parse(&format!("ssh://{scp_host}")).ok()?;
    Some(GitRemoteRepository {
        host: url.host_str()?.to_owned(),
        path,
    })
}

/// `/^([a-z][a-z0-9+.-]*):\/\/(?:([^/?#:@]*)(?::[^/?#]*)?@)?([^?#]*)/` on a lower-case remote,
/// returning the scheme, the user (empty when absent) and the rest up to a query or fragment.
fn url_parts(remote: &str) -> Option<(&str, &str, &str)> {
    if !remote.as_bytes().first()?.is_ascii_lowercase() {
        return None;
    }
    let scheme_end = remote
        .find(|character: char| {
            !(character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '+' | '.' | '-'))
        })
        .unwrap_or(remote.len());
    let scheme = &remote[..scheme_end];
    let after = remote[scheme_end..].strip_prefix("://")?;
    let user_end = after.find(['/', '?', '#', ':', '@']).unwrap_or(after.len());
    let (user, rest_start) = match after[user_end..].chars().next() {
        Some('@') => (&after[..user_end], user_end + 1),
        Some(':') => {
            // The password runs to the last `@` before the path, query or fragment.
            let authority_end = after.find(['/', '?', '#']).unwrap_or(after.len());
            match after[..authority_end].rfind('@') {
                Some(at) => (&after[..user_end], at + 1),
                None => ("", 0),
            }
        }
        _ => ("", 0),
    };
    let rest = &after[rest_start..];
    let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    Some((scheme, user, rest))
}

/// `host/path` for a remote that names a host, otherwise the remote itself, lower case. A host
/// that spells repositories differently over SSH or treats `.git` literally has its source control
/// registry's `repositoryKeyFromRemote` rewrite this, so persisted keys come from that, not here.
pub fn normalize_git_remote_url(value: &str) -> String {
    if let Some(repository) = parse_git_remote_repository(value, false) {
        return format!("{}/{}", repository.host, repository.path);
    }
    // The key is shown to clients and persisted, so a URL it cannot parse keeps only what names
    // the repository: no password, query or fragment, and a user only over SSH, where it is a
    // login name.
    let remote = lower_case_remote(value, strip_git_suffix);
    let Some((scheme, user, rest)) = url_parts(&remote) else {
        return remote;
    };
    let login = if scheme == "ssh" && !user.is_empty() {
        format!("{user}@")
    } else {
        String::new()
    };
    lower_case_remote(&format!("{scheme}://{login}{rest}"), strip_git_suffix)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn repo(host: &str, path: &str) -> Option<GitRemoteRepository> {
        Some(GitRemoteRepository {
            host: host.to_owned(),
            path: path.to_owned(),
        })
    }

    /// `(value, parse, parse keeping .git, normalize)`, produced by the TypeScript in Node 24.
    type Case = (
        &'static str,
        Option<(&'static str, &'static str)>,
        Option<(&'static str, &'static str)>,
        &'static str,
    );

    const CASES: &[Case] = &[
        (
            "git@github.com:Owner/Repo.git",
            Some(("github.com", "owner/repo")),
            Some(("github.com", "owner/repo.git")),
            "github.com/owner/repo",
        ),
        (
            "https://GitHub.com/owner/repo.git/",
            Some(("github.com", "owner/repo")),
            Some(("github.com", "owner/repo.git")),
            "github.com/owner/repo",
        ),
        (
            "ssh://git@host:2222/a/b.git",
            Some(("host", "a/b")),
            Some(("host", "a/b.git")),
            "host/a/b",
        ),
        (
            "https://user:pw@host/a/b.git?x#y",
            Some(("host", "a/b")),
            Some(("host", "a/b.git")),
            "host/a/b",
        ),
        (
            "git://host/a/b",
            Some(("host", "a/b")),
            Some(("host", "a/b")),
            "host/a/b",
        ),
        (
            "[::1]:a/b",
            Some(("[::1]", "a/b")),
            Some(("[::1]", "a/b")),
            "[::1]/a/b",
        ),
        (
            "ssh://[::1]/a/b",
            Some(("[::1]", "a/b")),
            Some(("[::1]", "a/b")),
            "[::1]/a/b",
        ),
        ("C:/repo", None, None, "c:/repo"),
        ("/local/path", None, None, "/local/path"),
        (
            "https://host/a%20(b)/c",
            Some(("host", "a%20(b)/c")),
            Some(("host", "a%20(b)/c")),
            "host/a%20(b)/c",
        ),
        (
            "https://host/a (b)/c",
            Some(("host", "a%20(b)/c")),
            Some(("host", "a%20(b)/c")),
            "host/a%20(b)/c",
        ),
        (
            "https://bücher.de/a/b",
            Some(("xn--bcher-kva.de", "a/b")),
            Some(("xn--bcher-kva.de", "a/b")),
            "xn--bcher-kva.de/a/b",
        ),
        ("https://host/onlyone", None, None, "https://host/onlyone"),
        ("weird://x@host/a?b#c", None, None, "weird://host/a"),
        ("ssh://user:pw@host/a?b", None, None, "ssh://user@host/a"),
        // Extra cases, also checked against the TypeScript in Node 24.
        (
            "host:a@b/c",
            Some(("host", "a%40b/c")),
            Some(("host", "a%40b/c")),
            "host/a%40b/c",
        ),
        (
            "ssh://bücher.de/a/b",
            Some(("b%C3%BCcher.de", "a/b")),
            Some(("b%C3%BCcher.de", "a/b")),
            "b%C3%BCcher.de/a/b",
        ),
        (
            "[::FFFF:1.2.3.4]:x/y",
            Some(("[::ffff:102:304]", "x/y")),
            Some(("[::ffff:102:304]", "x/y")),
            "[::ffff:102:304]/x/y",
        ),
        ("[1.2]:a/b", None, None, "[1.2]:a/b"),
        ("ssh://u:p@q@host/a", None, None, "ssh://u@host/a"),
        ("ssh://@host/a", None, None, "ssh://host/a"),
        ("x://", None, None, "x:"),
    ];

    #[test]
    fn git_remote_table_matches_typescript() {
        for (value, parsed, parsed_keep, normalized) in CASES {
            assert_eq!(
                parse_git_remote_repository(value, false),
                parsed.and_then(|(host, path)| repo(host, path)),
                "parse {value}"
            );
            assert_eq!(
                parse_git_remote_repository(value, true),
                parsed_keep.and_then(|(host, path)| repo(host, path)),
                "parse keeping .git {value}"
            );
            assert_eq!(
                normalize_git_remote_url(value),
                *normalized,
                "normalize {value}"
            );
        }
    }

    #[test]
    fn maps_ssh_over_443_hosts_to_their_web_host() {
        for (remote, host, path, normalized) in [
            (
                "git@github.com:Owner/Repo.git",
                "github.com",
                "owner/repo",
                "github.com/owner/repo",
            ),
            (
                "git@ssh.github.com:Owner/Repo.git",
                "github.com",
                "owner/repo",
                "github.com/owner/repo",
            ),
            (
                "ssh://git@altssh.gitlab.com:443/Group/Project.git",
                "gitlab.com",
                "group/project",
                "gitlab.com/group/project",
            ),
        ] {
            assert_eq!(
                parse_git_remote_repository(remote, false),
                repo(host, path),
                "{remote}"
            );
            assert_eq!(normalize_git_remote_url(remote), normalized, "{remote}");
        }
    }

    #[test]
    fn scp_remotes_accept_any_user_name_before_the_host() {
        for (remote, host, path) in [
            ("user+tag@host:a/b", "host", "a/b"),
            ("user@domain@host:a/b", "host", "a/b"),
            ("name+tag@domain@host:a/b", "host", "a/b"),
            ("user+tag@[::1]:a/b", "[::1]", "a/b"),
            ("host:a@b/c", "host", "a%40b/c"),
            ("host:a@b:c/d", "host", "a%40b%3ac/d"),
        ] {
            assert_eq!(
                parse_git_remote_repository(remote, false),
                repo(host, path),
                "{remote}"
            );
        }
        assert_eq!(normalize_git_remote_url("host:a@b:c/d"), "host/a%40b%3ac/d");
    }

    #[test]
    fn git_remote_canonical_repository_path_matches_typescript() {
        for (path, expected) in [
            ("a%20(b)", "a%20(b)"),
            ("a%20%28b%29", "a%20(b)"),
            ("a (b)", "a%20(b)"),
            ("%C3%84x", "%c3%a4x"),
            ("Ä", "%c3%a4"),
            ("bad%zz", "bad%zz"),
        ] {
            assert_eq!(canonical_repository_path(path), expected, "{path}");
        }
    }

    #[test]
    fn git_remote_decode_rejects_what_decode_uri_component_throws_on() {
        assert_eq!(decode_uri_component("%"), None);
        assert_eq!(decode_uri_component("%4"), None);
        assert_eq!(decode_uri_component("%C3"), None);
        assert_eq!(decode_uri_component("%C3x"), None);
        assert_eq!(decode_uri_component("%80"), None);
        assert_eq!(decode_uri_component("%C0%AF"), None);
        assert_eq!(decode_uri_component("%ED%A0%80"), None);
        assert_eq!(decode_uri_component("%41%c3%a4b").as_deref(), Some("Aäb"));
    }
}
