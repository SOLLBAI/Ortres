//! Port of `packages/source-control-gitcafe/src/server/gitCafeHosts.ts`.
#![allow(dead_code)]

use std::sync::LazyLock;

use ortres_shared::js_text::js_trim;
use regex::Regex;

pub use super::shared_definition::GITCAFE_HOSTS;

pub fn git_cafe_host(host: &str) -> Option<&'static str> {
    let normalized = js_trim(host).to_lowercase();
    GITCAFE_HOSTS
        .into_iter()
        .find(|candidate| *candidate == normalized)
}

pub fn is_git_cafe_host(host: &str) -> bool {
    git_cafe_host(host).is_some()
}

static REPOSITORY: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$").ok());
static REMOTE_PATTERNS: LazyLock<[Option<Regex>; 3]> = LazyLock::new(|| {
    [
        r"(?i)^https?://(?:[^@/]+@)?([^/:]+)(?::[0-9]+)?/(.+)$",
        r"(?i)^ssh://(?:[^@/]+@)?([^/:]+)(?::[0-9]+)?/(.+)$",
        r"^(?:[^@/:]+@)?([^/:]+):(.+)$",
    ]
    .map(|pattern| Regex::new(pattern).ok())
});

pub fn git_cafe_repository_path(path: &str) -> Option<String> {
    let path = js_trim(path).trim_end_matches('/');
    let repository = path.strip_suffix(".git").unwrap_or(path);
    REPOSITORY
        .as_ref()?
        .is_match(repository)
        .then(|| repository.to_string())
}

/// A repository on one of GitCafe's hosts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCafeRemote {
    pub host: &'static str,
    pub repository: String,
}

pub fn parse_git_cafe_remote(url: &str) -> Option<GitCafeRemote> {
    let captures = REMOTE_PATTERNS
        .iter()
        .flatten()
        .find_map(|pattern| pattern.captures(js_trim(url)))?;
    Some(GitCafeRemote {
        host: git_cafe_host(captures.get(1)?.as_str())?,
        repository: git_cafe_repository_path(captures.get(2)?.as_str())?,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn knows_exactly_the_production_and_staging_hosts() {
        assert_eq!(GITCAFE_HOSTS, ["git.cafe", "staging.git.cafe"]);
        assert!(is_git_cafe_host("Git.Cafe"));
        assert!(is_git_cafe_host("staging.git.cafe"));
        for host in [
            "cafe",
            "evil.git.cafe",
            "git.cafe.example.com",
            "github.com",
        ] {
            assert!(!is_git_cafe_host(host), "{host}");
        }
    }

    #[test]
    fn reads_the_host_and_repository_of_a_remote() {
        for (url, host) in [
            (
                "https://staging.git.cafe/team/project.git/",
                "staging.git.cafe",
            ),
            ("ssh@git.cafe:team/project.git", "git.cafe"),
            ("ssh://git@git.cafe/team/project.git", "git.cafe"),
            ("ssh://git.cafe/team/project.git", "git.cafe"),
            ("ssh://git.cafe:2222/team/project.git", "git.cafe"),
            ("git.cafe:team/project.git", "git.cafe"),
        ] {
            assert_eq!(
                parse_git_cafe_remote(url),
                Some(GitCafeRemote {
                    host,
                    repository: "team/project".to_string(),
                }),
                "{url}"
            );
        }
    }

    #[test]
    fn is_not_a_git_cafe_repository() {
        for url in [
            "https://evil.git.cafe/team/project.git",
            "https://git.cafe/team/nested/project.git",
            "team/project",
        ] {
            assert_eq!(parse_git_cafe_remote(url), None, "{url}");
        }
    }
}
