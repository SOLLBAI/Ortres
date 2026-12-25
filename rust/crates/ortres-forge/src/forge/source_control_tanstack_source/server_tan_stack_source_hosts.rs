#![allow(dead_code)]
//! Port of `packages/source-control-tanstack-source/src/server/tanStackSourceHosts.ts`.

use reqwest::Url;

use ortres_shared::js_text::js_trim;

use super::shared_definition::{TANSTACK_SOURCE_HOST, without_owner_mark};

/// `TANSTACK_SOURCE_HOSTS`
pub const TANSTACK_SOURCE_HOSTS: [&str; 1] = [TANSTACK_SOURCE_HOST];

/// `TanStackSourceHost`
pub type TanStackSourceHost = &'static str;

/// `tanStackSourceHost`: the host's constant when `host` names it (trimmed, case-insensitive).
pub fn tan_stack_source_host(host: &str) -> Option<TanStackSourceHost> {
    let normalized = js_trim(host).to_lowercase();
    TANSTACK_SOURCE_HOSTS
        .into_iter()
        .find(|candidate| *candidate == normalized)
}

/// `SEGMENT`: `^[A-Za-z0-9_.-]+$`
fn is_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
        })
}

/// `tanStackSourceRepositoryPath`: `owner/name` from the API spelling or either web spelling of
/// the owner, with `.git` dropped.
pub fn tan_stack_source_repository_path(path: &str) -> Option<String> {
    let trimmed = js_trim(path).trim_matches('/');
    let without_git = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let cleaned = without_owner_mark(without_git);
    let mut segments = cleaned.split('/');
    let owner = segments.next()?;
    let name = segments.next()?;
    if segments.next().is_some() {
        return None;
    }
    [owner, name]
        .into_iter()
        .all(|segment| is_segment(segment) && segment != "." && segment != "..")
        .then(|| format!("{owner}/{name}"))
}

/// `parseTanStackSourceRemote`: the host and `owner/name` of an HTTPS (or HTTP) remote at
/// `https://<host>/@<owner>/<repo>.git`.
pub fn parse_tan_stack_source_remote(url: &str) -> Option<(TanStackSourceHost, String)> {
    let parsed = Url::parse(js_trim(url)).ok()?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return None;
    }
    let host = tan_stack_source_host(parsed.host_str()?)?;
    if !parsed.path().starts_with("/@") {
        return None;
    }
    let repository = tan_stack_source_repository_path(parsed.path())?;
    Some((host, repository))
}

/// `webRepositoryUrl`
pub fn web_repository_url(host: &str, repository: &str) -> String {
    format!("https://{host}/@{repository}")
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    // TS: tanStackSourceRepositoryPath it.each
    #[test]
    fn reads_a_repository_path_as_owner_and_name() {
        let cases = [
            ("acme/web", Some("acme/web")),
            ("@acme/web", Some("acme/web")),
            // Clients without this host's definition percent-encode the owner's `@`.
            ("%40acme/web", Some("acme/web")),
            ("/@acme/web.git/", Some("acme/web")),
            ("acme/web.private", Some("acme/web.private")),
            ("acme", None),
            ("acme/web/extra", None),
            ("acme/..", None),
        ];
        for (path, repository) in cases {
            assert_eq!(
                tan_stack_source_repository_path(path),
                repository.map(str::to_string),
                "path {path}"
            );
        }
    }

    #[test]
    fn host_match_ignores_case_and_surrounding_space() {
        assert_eq!(
            tan_stack_source_host("  SOURCE.tanstack.com "),
            Some("source.tanstack.com")
        );
        assert_eq!(tan_stack_source_host("github.com"), None);
    }

    #[test]
    fn parses_a_tanstack_https_remote() {
        assert_eq!(
            parse_tan_stack_source_remote("https://source.tanstack.com/@acme/web.git"),
            Some(("source.tanstack.com", "acme/web".to_string()))
        );
        assert_eq!(
            parse_tan_stack_source_remote("https://source.tanstack.com/acme/web"),
            None
        );
        assert_eq!(
            parse_tan_stack_source_remote("ssh://source.tanstack.com/@acme/web"),
            None
        );
    }

    #[test]
    fn web_url_uses_the_owner_mark() {
        assert_eq!(
            web_repository_url("source.tanstack.com", "acme/web"),
            "https://source.tanstack.com/@acme/web"
        );
    }
}
