#![allow(dead_code)]

//! The link identity half of `makeThreadPullRequests`
//! (`packages/source-control-core/src/shared/threadPullRequests.ts`).

use ortres_shared::git_remote::canonical_repository_path;
use ortres_shared::url::parse_url;
use serde_json::{Value, json};

use crate::payload_scalars::js_trim;
use crate::pull_request_links::thread_pull_requests_of as stored_pull_requests_of;

/// The parts of `ParsedChangeRequestUrl` that name a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRequestLink {
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub authority: Option<String>,
}

/// What `makeThreadPullRequests` picks from `SourceControlDefinitionRegistry`; the hosts it
/// knows are defined in ortresd.
pub trait ChangeRequestHosts {
    fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink>;
    fn canonical_repository_key(&self, key: &str) -> String;
    /// `findByRepositoryKey(key) !== undefined`.
    fn has_repository_key(&self, key: &str) -> bool;
}

#[derive(Debug, PartialEq, Eq)]
struct ThreadPullRequestKey {
    host: String,
    repository: String,
    number: u64,
}

fn lower(text: &str) -> String {
    js_trim(text).to_lowercase()
}

fn text<'a>(link: &'a Value, key: &str) -> &'a str {
    link.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn number(link: &Value) -> u64 {
    link.get("number")
        .and_then(Value::as_u64)
        .unwrap_or_default()
}

fn canonical_key(
    hosts: &dyn ChangeRequestHosts,
    host: &str,
    repository: &str,
    number: u64,
) -> ThreadPullRequestKey {
    let canonical =
        hosts.canonical_repository_key(&format!("{}/{}", lower(host), lower(repository)));
    let (host, repository) = canonical.split_once('/').unwrap_or((&canonical, ""));
    ThreadPullRequestKey {
        host: host.to_owned(),
        repository: repository.to_owned(),
        number,
    }
}

/// `normalizeThreadPullRequestKey` for a stored link, which always has a URL.
fn key_of(hosts: &dyn ChangeRequestHosts, link: &Value) -> ThreadPullRequestKey {
    let repository = text(link, "repository");
    let number = number(link);
    let authority = hosts
        .parse_change_request_url(text(link, "url"))
        .filter(|parsed| {
            parsed.repository == canonical_repository_path(js_trim(repository))
                && parsed.number == number
        })
        .and_then(|parsed| parsed.authority);
    let host = authority.as_deref().unwrap_or(text(link, "host"));
    canonical_key(hosts, host, repository, number)
}

/// `threadPullRequestKeysEqual` for two stored links.
pub fn thread_pull_request_keys_equal(
    hosts: &dyn ChangeRequestHosts,
    left: &Value,
    right: &Value,
) -> bool {
    key_of(hosts, left) == key_of(hosts, right)
}

/// `legacyThreadPullRequestKey` without a fallback host.
fn legacy_key(hosts: &dyn ChangeRequestHosts, linked: &Value) -> ThreadPullRequestKey {
    let number = number(linked);
    let url = text(linked, "url");
    if let Some(parsed) = hosts
        .parse_change_request_url(url)
        .filter(|parsed| parsed.number == number)
        && (parsed.authority.is_some()
            || hosts.has_repository_key(&format!("{}/{}", parsed.host, parsed.repository)))
    {
        let host = parsed.authority.as_deref().unwrap_or(&parsed.host);
        return canonical_key(hosts, host, &parsed.repository, number);
    }
    let host = match parse_url(url, None) {
        Some(url) => lower(url.host_str().unwrap_or_default()),
        None => String::new(),
    };
    ThreadPullRequestKey {
        host: if host.is_empty() {
            "unknown".to_owned()
        } else {
            host
        },
        repository: lower(text(linked, "repository")),
        number,
    }
}

/// `threadPullRequestsOf` for an already normalized thread payload.
pub fn thread_pull_requests_of(hosts: &dyn ChangeRequestHosts, thread: &Value) -> Vec<Value> {
    if let Some(stored) = stored_pull_requests_of(thread) {
        return stored.as_array().cloned().unwrap_or_default();
    }
    let linked = &thread["linkedPullRequest"];
    let key = legacy_key(hosts, linked);
    vec![json!({
        "host": key.host,
        "repository": key.repository,
        "number": key.number,
        "url": linked["url"],
        "source": "manual",
        "linkedAt": "1970-01-01T00:00:00.000Z",
        "snapshot": null,
        "stack": null,
    })]
}

/// The `pullRequests` `applyThreadPullRequestLinkUpdate` gives the thread.
pub fn updated_thread_pull_requests(
    hosts: &dyn ChangeRequestHosts,
    thread: &Value,
    updated: &Value,
) -> Vec<Value> {
    let updated_key = key_of(hosts, updated);
    thread_pull_requests_of(hosts, thread)
        .into_iter()
        .map(|link| {
            if key_of(hosts, &link) == updated_key {
                updated.clone()
            } else {
                link
            }
        })
        .collect()
}
