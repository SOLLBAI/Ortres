//! Reads which pull request a URL is of, for every host the web app knows
//! (`parseChangeRequestUrl` of the `source-control-*` packages).

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

fn is_bitbucket(host: &str) -> bool {
    host.split('.').any(|part| part == "bitbucket")
}

/// Its number, and what its host calls it in short.
pub fn parse(url: &str) -> Option<(u64, &'static str)> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !["http", "https"]
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known))
    {
        return None;
    }
    let rest = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    let (authority, path) = rest.split_once('/')?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    let host = host.to_ascii_lowercase();
    let parts: Vec<&str> = path.split('/').collect();
    let is_named = |at: usize| {
        let before = &parts[..at];
        let route = match parts[at] {
            "pull" => {
                let is_cursor = matches!(&*host, "cursor.com" | "www.cursor.com");
                at == 2 || (at == 3 && is_cursor && parts[0] == "codebase")
            }
            "pulls" => true,
            "pull-requests" => at == 2 && is_bitbucket(&host),
            "merge_requests" => at >= 3 && parts[at - 1] == "-",
            "pullrequest" => parts[at - 2] == "_git",
            _ => false,
        };
        route && before.iter().all(|part| !part.is_empty())
    };
    let at = (2..parts.len().saturating_sub(1))
        .rev()
        .find(|at| is_named(*at))?;
    let digits = parts[at + 1];
    let is_number = !digits.is_empty() && digits.bytes().all(|digit| digit.is_ascii_digit());
    let number: u64 = is_number.then(|| digits.parse().ok())??;
    let label = if parts[at] == "merge_requests" {
        "MR"
    } else {
        "PR"
    };
    (1..=MAX_SAFE_INTEGER)
        .contains(&number)
        .then_some((number, label))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_number_from_the_url_of_every_host() {
        for (url, read) in [
            ("https://github.com/a/b/pull/12", Some((12, "PR"))),
            (
                "https://git.corp.example/a/b/pull/12/files?w=1#x",
                Some((12, "PR")),
            ),
            (
                "https://gitlab.com/a/b/c/-/merge_requests/7",
                Some((7, "MR")),
            ),
            ("https://codeberg.org/a/b/pulls/3", Some((3, "PR"))),
            (
                "https://bitbucket.org/a/b/pull-requests/4/diff",
                Some((4, "PR")),
            ),
            (
                "https://dev.azure.com/o/p/_git/r/pullrequest/5",
                Some((5, "PR")),
            ),
            ("https://cursor.com/codebase/a/b/pull/6", Some((6, "PR"))),
            ("https://gitcafe.com/a/b/pulls/8", Some((8, "PR"))),
            ("HTTPS://user@GitHub.com:443/a/b/pull/9", Some((9, "PR"))),
            ("https://example.com/a/b/pull-requests/4", None),
            ("https://github.com/a/b/issues/12", None),
            ("https://github.com/a/b/pull/0", None),
            ("https://github.com/a/b/pull/12x", None),
            ("https://github.com//b/pull/12", None),
            ("https://github.com/pull/12", None),
            ("ftp://github.com/a/b/pull/12", None),
            ("https://github.com", None),
            ("PR #12", None),
        ] {
            assert_eq!(parse(url), read, "{url}");
        }
    }
}
