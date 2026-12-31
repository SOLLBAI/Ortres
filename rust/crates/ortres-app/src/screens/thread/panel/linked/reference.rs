//! What can be typed to name a pull request (`pullRequestLinkInput.ts`).

use serde_json::Value;

use super::strings;
use crate::screens::pull_requests::detail::model::parse_change_request_url;

#[derive(Debug, PartialEq, Eq)]
pub struct Link {
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub url: String,
}

/// `None` while the text names nothing; `identity` is the repository of the thread's project.
pub fn resolve(text: &str, identity: Option<&Value>) -> Option<Result<Link, &'static str>> {
    let text = text.trim();
    if let Some((host, repository, number)) = parse_change_request_url(text) {
        return Some(Ok(Link {
            host,
            repository,
            number,
            url: text.to_owned(),
        }));
    }
    let digits = text.strip_prefix('#').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = digits.parse::<u64>().ok().filter(|number| *number > 0)?;
    Some(of_number(number, identity))
}

fn of_number(number: u64, identity: Option<&Value>) -> Result<Link, &'static str> {
    let identity = identity.ok_or(strings::NO_REPOSITORY)?;
    let repository = ortres_client::composer_pull_requests::repository_selector(identity)
        .ok_or(strings::NO_REPOSITORY)?;
    let route = match identity["provider"].as_str() {
        Some("github") => "pull",
        Some("gitlab") => "-/merge_requests",
        Some("bitbucket") => "pull-requests",
        Some("forgejo") => "pulls",
        _ => return Err(strings::UNKNOWN_HOST),
    };
    let host = identity["canonicalKey"]
        .as_str()
        .and_then(|key| key.split('/').next())
        .filter(|host| host.contains('.'))
        .ok_or(strings::UNKNOWN_HOST)?;
    let url = format!("https://{host}/{repository}/{route}/{number}");
    let (host, repository, number) = parse_change_request_url(&url).ok_or(strings::UNKNOWN_HOST)?;
    Ok(Link {
        host,
        repository,
        number,
        url,
    })
}
