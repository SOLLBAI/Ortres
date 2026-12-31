//! Where a commit of the project is on its host (`projectCommitUrl` and `buildCommitUrl`).

use ortres_shared::url::parse_url;
use serde_json::Value;

/// `remoteWebOrigin`: an HTTP remote on `host` names the server's web origin, port included.
fn web_origin(host: &str, remote_url: &str) -> String {
    let named = parse_url(remote_url, None).filter(|remote| {
        let port = remote.port().map(|port| format!(":{port}"));
        let name = remote.host_str().unwrap_or_default();
        matches!(remote.scheme(), "http" | "https")
            && (name.eq_ignore_ascii_case(host)
                || format!("{name}{}", port.unwrap_or_default()).eq_ignore_ascii_case(host))
    });
    match named {
        Some(remote) => remote.origin().ascii_serialization(),
        None => format!("https://{host}"),
    }
}

/// The page of the commit `sha` of the repository `identity` names (`RepositoryIdentity`).
pub fn commit_url(identity: &Value, sha: &str) -> Option<String> {
    let full = matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit());
    let (host, repository) = identity["canonicalKey"].as_str()?.split_once('/')?;
    if !full || host.is_empty() || repository.is_empty() {
        return None;
    }
    let route = match identity["provider"].as_str()? {
        "github" | "forgejo" | "gitcafe" | "azure-devops" | "tanstack-source" => "commit",
        "gitlab" => "-/commit",
        "bitbucket" => "commits",
        _ => return None,
    };
    let remote = identity["locator"]["remoteUrl"]
        .as_str()
        .unwrap_or_default();
    let base = match identity["webUrl"].as_str().filter(|url| !url.is_empty()) {
        Some(url) => url.to_owned(),
        None if identity["provider"] == "tanstack-source" => {
            format!("https://{host}/@{}", repository.trim_start_matches('@'))
        }
        None => format!("{}/{repository}", web_origin(host, remote.trim())),
    };
    let mut url = parse_url(&base, None)?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let below = format!(
        "{}/{route}/{}",
        url.path().trim_end_matches('/'),
        sha.to_ascii_lowercase()
    );
    url.set_path(&below);
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use serde_json::json;

    use super::*;

    #[test]
    fn names_the_commit_on_each_host() {
        let sha = "0123456789012345678901234567890123456789";
        let identity = |provider: &str| {
            json!({
                "provider": provider,
                "canonicalKey": "example.com/owner/name",
                "locator": { "remoteUrl": "git@example.com:owner/name.git" },
            })
        };
        assert_eq!(
            commit_url(&identity("gitlab"), sha),
            Some(format!("https://example.com/owner/name/-/commit/{sha}"))
        );
        assert_eq!(commit_url(&identity("github"), "0123456"), None);
        assert_eq!(commit_url(&identity("unknown"), sha), None);
    }
}
