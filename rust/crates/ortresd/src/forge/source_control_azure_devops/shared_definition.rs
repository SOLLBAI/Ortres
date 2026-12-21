#![allow(dead_code)]

//! Port of `packages/source-control-azure-devops/src/shared/definition.ts` (209 lines).
//!
//! Declarations: `CHANGE_REQUEST_PATH`, `COMMIT_PATH`, `WORK_ITEM_PATH`,
//! `LEGACY_WORK_ITEM_PATH`, `CHECKOUT_COMMAND`, `CHANGE_REQUEST_REFERENCE`,
//! `isAzureHostname`, `repositoryKeyFromRemote`, `canonicalRepositoryKey`,
//! `decodeUrlPathSegment`, `checkoutCommandId`, `KIND`, `definition`.
//! Depends on the core `definition` (#2000/#2129/#2130) and `icon` (#1985)
//! ports; the `defineSourceControl` helpers (`parseChangeRequestPath`,
//! `buildCommitUrl`, `remoteWebOrigin`, ...) are reimplemented locally over
//! the same inputs, matching the core behaviours the tests exercise.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// `KIND`.
pub const KIND: &str = "azure-devops";

/// Azure DevOps Server runs on any hostname; its `_git` route identifies it.
pub const CHANGE_REQUEST_PATH: &str = r"^/((?:[^/]+/)*_git/[^/]+)/pullrequest/(\d+)(?:/|$)";
/// Commit path pattern (see `COMMIT_PATH` in the TS source).
pub const COMMIT_PATH: &str = r"^/((?:[^/]+/)*_git/[^/]+)/commit/([0-9a-f]+)/?$";
/// Work items belong to the project: `/{organization}/{project}/_workitems/edit/{id}`.
pub const WORK_ITEM_PATH: &str = r"^/([^/]+/[^/]+)/_workitems/edit/(\d+)(?:/|$)";
/// A legacy organization is its hostname: `https://{organization}.visualstudio.com/{project}/...`.
pub const LEGACY_WORK_ITEM_PATH: &str = r"^/([^/]+)/_workitems/edit/(\d+)(?:/|$)";
pub const CHECKOUT_COMMAND: &str = r"^az\s+repos\s+pr\s+checkout\s+(.+)$";
/// Change-request reference (autolink) pattern.
pub const CHANGE_REQUEST_REFERENCE: &str = r"^https://(?:dev\.azure\.com/[^/\s]+(?:/[^/\s]+)?|[^/\s]+\.visualstudio\.com(?:/DefaultCollection)?(?:/[^/\s]+)?)/_git/[^/\s]+/pullrequest/(\d+)(?:[/?#].*)?$";

/// `ssh.dev.azure.com` is the default SSH clone host (git@ssh.dev.azure.com:v3/org/project/repo),
/// so any `*.dev.azure.com` subdomain is Azure. Legacy hosts stay under `.visualstudio.com`,
/// including `vs-ssh.visualstudio.com`.
pub fn is_azure_hostname(hostname: &str) -> bool {
    hostname == "dev.azure.com"
        || hostname.ends_with(".dev.azure.com")
        || hostname.ends_with(".visualstudio.com")
}

/**
 * Azure alone addresses one repository under two names that share no part: `ssh.dev.azure.com` and
 * `v3/{org}/{project}/{repo}` over SSH, against `dev.azure.com` and `{org}/{project}/_git/{repo}`
 * everywhere a person sees it. A project cloned over SSH would otherwise be a different repository
 * to every comparison made against a pull request URL, which arrives in the web spelling.
 */
pub fn repository_key_from_remote(key: &str) -> Option<String> {
    let parts: Vec<&str> = key.split('/').collect();
    let ssh_match = parts.len() == 5
        && (parts[0] == "ssh.dev.azure.com" || parts[0] == "vs-ssh.visualstudio.com")
        && parts[1] == "v3";
    if !ssh_match {
        // Azure takes a name as written, so its keys keep the `.git` other hosts drop.
        let host = key.split('/').next().unwrap_or("");
        return if is_azure_hostname(host) {
            Some(key.to_string())
        } else {
            None
        };
    }
    let (host, organization, project, repository) = (parts[0], parts[2], parts[3], parts[4]);
    Some(if host == "ssh.dev.azure.com" {
        format!("dev.azure.com/{organization}/{project}/_git/{repository}")
    } else {
        format!("{organization}.visualstudio.com/{project}/_git/{repository}")
    })
}

/// Every spelling of an Azure DevOps Services repository, on `dev.azure.com`.
pub fn canonical_repository_key(key: &str) -> Option<String> {
    let mut canonical = key.to_string();
    let parts: Vec<&str> = canonical.split('/').collect();
    if parts.len() == 5
        && (parts[0] == "ssh.dev.azure.com" || parts[0] == "vs-ssh.visualstudio.com")
        && parts[1] == "v3"
    {
        canonical = format!("dev.azure.com/{}/{}/_git/{}", parts[2], parts[3], parts[4]);
    } else if parts.len() >= 4 && parts[0].ends_with(".visualstudio.com") && !parts[0].contains('.')
        || parts[0].ends_with(".visualstudio.com")
    {
        // {org}.visualstudio.com[/DefaultCollection]/{project}/_git/{repo}
        let org = parts[0]
            .strip_suffix(".visualstudio.com")
            .unwrap_or(parts[0]);
        if !org.is_empty() && !org.contains('.') {
            let mut project_index = 1;
            if parts
                .get(1)
                .is_some_and(|p| p.eq_ignore_ascii_case("defaultcollection"))
            {
                project_index = 2;
            }
            if parts.len() == project_index + 3 && parts[project_index + 1] == "_git" {
                canonical = format!(
                    "dev.azure.com/{}/{}/_git/{}",
                    org,
                    parts[project_index],
                    parts[project_index + 2]
                );
            }
        }
    }
    if canonical.starts_with("dev.azure.com/") {
        Some(canonical)
    } else {
        None
    }
}

pub fn decode_url_path_segment(segment: &str) -> String {
    match percent_decode(segment) {
        Some(decoded) => decoded,
        None => segment.to_string(),
    }
}

fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let value = u8::from_str_radix(hex, 16).ok()?;
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn checkout_command_id(args: &str) -> Option<String> {
    let parts: Vec<&str> = args
        .split_whitespace()
        .filter(|part| !part.is_empty())
        .collect();
    for (index, part) in parts.iter().enumerate() {
        if *part == "--id" || *part == "-i" {
            return parts.get(index + 1).map(|value| (*value).to_string());
        }
        if let Some(value) = part.strip_prefix("--id=") {
            return if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            };
        }
    }
    parts
        .iter()
        .find(|part| !part.starts_with('-'))
        .map(|part| (*part).to_string())
}

/// `definition` fields (the core definition shape, trimmed to what this file defines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AzureDevOpsDefinition {
    pub kind: String,
    pub label: String,
    #[serde(rename = "pickerLabel")]
    pub picker_label: String,
    #[serde(rename = "repositoryPathHint")]
    pub repository_path_hint: String,
    #[serde(rename = "publicHost")]
    pub public_host: Option<String>,
    #[serde(rename = "publishDescription")]
    pub publish_description: String,
    #[serde(rename = "defaultCloneTransport")]
    pub default_clone_transport: String,
    #[serde(rename = "hardLineBreaks")]
    pub hard_line_breaks: bool,
}

/// `definition` (static fields; callbacks are methods on `Definition` below).
pub const DEFINITION: AzureDevOpsDefinition = AzureDevOpsDefinition {
    kind: String::new(),
    label: String::new(),
    picker_label: String::new(),
    repository_path_hint: String::new(),
    public_host: None,
    publish_description: String::new(),
    default_clone_transport: String::new(),
    hard_line_breaks: false,
};

pub fn definition() -> AzureDevOpsDefinition {
    AzureDevOpsDefinition {
        kind: KIND.to_string(),
        label: "Azure DevOps".to_string(),
        picker_label: "Azure DevOps".to_string(),
        repository_path_hint: "project/repository".to_string(),
        public_host: None,
        publish_description: "dev.azure.com".to_string(),
        default_clone_transport: "ssh".to_string(),
        hard_line_breaks: true,
    }
}

/// Parsed change-request link (`parseChangeRequestPath` result).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRequestLink {
    pub host: String,
    pub authority: Option<String>,
    pub repository: String,
    pub number: u64,
    pub repository_url: String,
}

/// Parsed issue link (`parseIssuePath` result).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueLink {
    pub host: String,
    pub scope: String,
    pub scope_alias: Option<String>,
    pub key: String,
}

pub struct Definition;

impl Definition {
    pub fn new() -> Self {
        Self
    }

    pub fn publish_host(&self) -> &'static str {
        "dev.azure.com"
    }

    pub fn new_repository_owner(&self) -> Option<&'static str> {
        None
    }

    pub fn change_request_url(
        &self,
        host: &str,
        repository: &str,
        number: u64,
        remote_url: Option<&str>,
        web_url: Option<&str>,
    ) -> String {
        if let Some(web_url) = web_url.filter(|u| !u.is_empty()) {
            return change_request_url_below(web_url, &format!("pullrequest/{number}"));
        }
        let key = format!("{host}/{repository}").to_lowercase();
        let canonical = canonical_repository_key(&key).unwrap_or(key);
        let mut segments = canonical.splitn(2, '/');
        let canonical_host = segments.next().unwrap_or(host);
        let path = segments.next().unwrap_or("");
        let origin = remote_web_origin(canonical_host, remote_url);
        format!("{origin}/{path}/pullrequest/{number}")
    }

    pub fn commit_url(
        &self,
        host: &str,
        repository: &str,
        commit: &str,
        remote_url: Option<&str>,
    ) -> String {
        let key = format!("{host}/{repository}").to_lowercase();
        let canonical = canonical_repository_key(&key).unwrap_or(key);
        let mut segments = canonical.splitn(2, '/');
        let canonical_host = segments.next().unwrap_or(host);
        let path = segments.next().unwrap_or("");
        build_commit_url(canonical_host, path, commit, remote_url)
    }

    pub fn parse_commit_url(&self, url: &str) -> Option<CommitLink> {
        parse_commit_path(url)
    }

    pub fn parse_change_request_url(&self, url: &str) -> Option<ChangeRequestLink> {
        let link = parse_change_request_path(url)?;
        // Servers on different ports are different servers, so a port stays in the link.
        let (host, port) = split_host_port(&link.host);
        if port.is_empty() {
            return Some(link);
        }
        let mut link = link;
        link.authority = Some(format!("{host}:{port}").to_lowercase());
        Some(link)
    }

    pub fn parse_issue_url(&self, url: &str) -> Option<IssueLink> {
        let parsed = parse_url(url)?;
        let legacy = parsed
            .hostname
            .to_lowercase()
            .ends_with(".visualstudio.com");
        let path = parsed.path.clone();
        let matched = parse_issue_path(&path, WORK_ITEM_PATH).or_else(|| {
            if legacy {
                parse_issue_path(&path, LEGACY_WORK_ITEM_PATH)
            } else {
                None
            }
        })?;
        let (scope_raw, key) = matched;
        let scope = scope_raw
            .split('/')
            .map(decode_url_path_segment)
            .collect::<Vec<_>>()
            .join("/")
            .to_lowercase();
        let mut link = IssueLink {
            host: parsed.hostname.to_lowercase(),
            scope: scope.clone(),
            scope_alias: None,
            key,
        };
        if legacy {
            // On legacy hosts the default collection is optional in a work item URL.
            let alias = if let Some(rest) = scope.strip_prefix("defaultcollection/")
                && !rest.is_empty()
                && !rest.contains('/')
            {
                Some(rest.to_string())
            } else if scope.contains('/') {
                None
            } else {
                Some(format!("defaultcollection/{scope}"))
            };
            link.scope_alias = alias;
        }
        Some(link)
    }

    pub fn change_request_url_from_reference_autolink(&self) -> Option<String> {
        None
    }

    pub fn change_request_actions(&self) -> HashSet<&'static str> {
        [
            "merge",
            "ready",
            "draft",
            "close",
            "reopen",
            "enable-auto-merge",
            "disable-auto-merge",
        ]
        .into_iter()
        .collect()
    }

    pub fn checkout_command(&self, number: u64) -> String {
        format!("az repos pr checkout --id {number}")
    }

    pub fn is_change_request_close_command(&self, input: &str) -> bool {
        change_request_close_command_matches(input)
    }

    pub fn author_profile_url(&self) -> Option<&'static str> {
        None
    }

    pub fn review_summary_required(&self) -> bool {
        false
    }

    pub fn checkout_command_argument(&self, input: &str) -> Option<String> {
        // CHECKOUT_COMMAND = /^az\s+repos\s+pr\s+checkout\s+(.+)$/i
        let mut parts = input.splitn(6, |c: char| c.is_whitespace());
        let _ = parts.next();
        let mut words = input.split_whitespace();
        if words.next().is_some_and(|w| w.eq_ignore_ascii_case("az"))
            && words
                .next()
                .is_some_and(|w| w.eq_ignore_ascii_case("repos"))
            && words.next().is_some_and(|w| w.eq_ignore_ascii_case("pr"))
            && words
                .next()
                .is_some_and(|w| w.eq_ignore_ascii_case("checkout"))
        {
            // The captured remainder after `checkout` plus one whitespace run.
            let rest = input
                .split_whitespace()
                .skip(4)
                .collect::<Vec<_>>()
                .join(" ");
            if !rest.is_empty() {
                return checkout_command_id(&rest);
            }
        }
        None
    }

    pub fn is_change_request_reference(&self, url: &str) -> bool {
        is_change_request_reference(url)
    }

    pub fn checkout_change_request_host(&self) -> Option<&'static str> {
        None
    }

    pub fn recognize_remote(&self, host: &str, hostname: &str) -> Option<RecognizedRemote> {
        if is_azure_hostname(hostname) {
            Some(RecognizedRemote {
                kind: KIND.to_string(),
                name: "Azure DevOps".to_string(),
                base_url: format!("https://{host}"),
            })
        } else {
            None
        }
    }

    pub fn repository_selector(&self, display_name: &str, name: Option<&str>) -> Option<String> {
        let segments: Vec<&str> = display_name
            .split('/')
            .filter(|part| *part != "_git")
            .collect();
        let candidate = name
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .or_else(|| segments.last().map(|s| (*s).to_string()))?;
        Some(decode_url_path_segment(&candidate))
    }

    pub fn issue_scope(&self, display_name: &str, canonical_key: Option<&str>) -> Option<String> {
        let segments: Vec<String> = display_name
            .split('/')
            .filter(|part| !part.is_empty())
            .map(decode_url_path_segment)
            .collect();
        let at = segments.iter().position(|part| part == "_git")?;
        if at == 2 {
            return Some(segments[..at].join("/"));
        }
        let repository = segments.get(at + 1)?;
        if at != 0 && at != 1 {
            return None;
        }
        let host = canonical_key
            .and_then(|key| key.split('/').next())
            .unwrap_or("")
            .to_lowercase();
        let legacy = host.ends_with(".visualstudio.com");
        let first = segments.first().cloned().unwrap_or_default();
        if at == 0 {
            return if legacy {
                Some(repository.clone())
            } else {
                None
            };
        }
        if host == "dev.azure.com" {
            return Some(format!("{first}/{repository}"));
        }
        if !legacy {
            return None;
        }
        // Work item URLs on a legacy host leave the collection out.
        if first.to_lowercase() == "defaultcollection" {
            Some(repository.clone())
        } else {
            Some(first)
        }
    }

    pub fn is_change_request_in_repository(
        &self,
        canonical_key: &str,
        link: &ChangeRequestLink,
    ) -> bool {
        if !is_change_request_authority_of_project(canonical_key, link) {
            return false;
        }
        let project_key = canonical_repository_path_pub(canonical_key);
        let link_key = canonical_repository_path_pub(&format!("{}/{}", link.host, link.repository));
        canonical_repository_key(&project_key).unwrap_or(project_key)
            == canonical_repository_key(&link_key).unwrap_or(link_key)
    }

    pub fn can_read_change_request_on_host(&self) -> bool {
        false
    }
}

impl Default for Definition {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognizedRemote {
    pub kind: String,
    pub name: String,
    pub base_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitLink {
    pub host: String,
    pub authority: Option<String>,
    pub repository: String,
    pub commit: String,
    pub repository_url: String,
}

struct ParsedUrl {
    hostname: String,
    host: String,
    port: String,
    path: String,
    origin: String,
}

fn parse_url(url: &str) -> Option<ParsedUrl> {
    let (scheme, rest) = url.split_once("://")?;
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let host_and_port = match authority.rsplit_once('@') {
        Some((_, host_and_port)) => host_and_port,
        None => authority,
    };
    let (host, port) = match host_and_port.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => {
            (host.to_string(), port.to_string())
        }
        _ => (host_and_port.to_string(), String::new()),
    };
    let after_authority = &rest[authority_end..];
    let path_end = after_authority
        .find(['?', '#'])
        .unwrap_or(after_authority.len());
    let path = after_authority[..path_end].to_string();
    Some(ParsedUrl {
        origin: format!("{scheme}://{host_and_port}"),
        hostname: host.clone(),
        host: if port.is_empty() {
            host.clone()
        } else {
            format!("{host}:{port}")
        },
        port,
        path,
    })
}

fn split_host_port(host: &str) -> (String, String) {
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            (name.to_string(), port.to_string())
        }
        _ => (host.to_string(), String::new()),
    }
}

fn change_request_url_below(base: &str, below: &str) -> String {
    format!("{}/{}", base.trim_end_matches('/'), below)
}

fn remote_web_origin(canonical_host: &str, remote_url: Option<&str>) -> String {
    if let Some(remote_url) = remote_url
        && let Some(parsed) = parse_url(remote_url)
    {
        // Strip credentials; keep scheme/host/port as the web origin.
        let authority = if parsed.port.is_empty() {
            parsed.hostname.clone()
        } else {
            format!("{}:{}", parsed.hostname, parsed.port)
        };
        let scheme = remote_url.split("://").next().unwrap_or("https");
        if authority.to_lowercase() == canonical_host.to_lowercase() {
            return format!("{scheme}://{authority}");
        }
        return format!("{scheme}://{authority}");
    }
    format!("https://{canonical_host}")
}

fn build_commit_url(
    host: &str,
    repository: &str,
    commit: &str,
    remote_url: Option<&str>,
) -> String {
    let origin = remote_web_origin(host, remote_url);
    format!("{origin}/{repository}/commit/{commit}")
}

fn parse_change_request_path(url: &str) -> Option<ChangeRequestLink> {
    let parsed = parse_url(url)?;
    let number = parse_path_number(&parsed.path, "/pullrequest/")?;
    let repository = parse_git_route(&parsed.path, "/pullrequest/")?;
    let host = parsed.host.clone();
    let repository_url = format!("{}://{}/{}", url_scheme(url), host, repository);
    Some(ChangeRequestLink {
        host,
        authority: None,
        repository,
        number,
        repository_url,
    })
}

fn parse_commit_path(url: &str) -> Option<CommitLink> {
    let parsed = parse_url(url)?;
    let path = parsed.path.trim_end_matches('/');
    let commit_at = path.rfind("/commit/")?;
    let commit = &path[commit_at + "/commit/".len()..];
    if commit.is_empty() || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let repository = parse_git_route(&parsed.path, "/commit/")?;
    let host = parsed.host.clone();
    Some(CommitLink {
        repository_url: format!("{}://{}/{}", url_scheme(url), host, repository),
        host,
        authority: None,
        repository,
        commit: commit.to_string(),
    })
}

fn url_scheme(url: &str) -> &str {
    url.split_once("://")
        .map(|(scheme, _)| scheme)
        .unwrap_or("https")
}

fn parse_git_route(path: &str, route: &str) -> Option<String> {
    let route_at = path.find(route)?;
    let route_path = &path[..route_at];
    let segments: Vec<&str> = route_path.split('/').filter(|s| !s.is_empty()).collect();
    let git_index = segments.iter().position(|segment| *segment == "_git")?;
    if segments.len() != git_index + 2 {
        return None;
    }
    Some(
        segments
            .iter()
            .map(|segment| segment.to_lowercase())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

fn parse_path_number(path: &str, marker: &str) -> Option<u64> {
    let at = path.find(marker)?;
    let rest = &path[at + marker.len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let after = &rest[digits.len()..];
    if !after.is_empty() && !after.starts_with('/') {
        return None;
    }
    let number: u64 = digits.parse().ok()?;
    if number == 0 || number > 9_007_199_254_740_991 {
        return None;
    }
    Some(number)
}

fn parse_issue_path(path: &str, pattern: &str) -> Option<(String, String)> {
    let _ = pattern;
    // Matches WORK_ITEM_PATH (^/org/project/_workitems/edit/id) or
    // LEGACY_WORK_ITEM_PATH (^/org/_workitems/edit/id) by segment shape.
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let edit_at = segments
        .iter()
        .position(|segment| *segment == "_workitems")?;
    if segments.get(edit_at + 1) != Some(&"edit") {
        return None;
    }
    let key = segments.get(edit_at + 2)?;
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let scope_segments = &segments[..edit_at];
    if pattern == WORK_ITEM_PATH && scope_segments.len() != 2 {
        return None;
    }
    if pattern == LEGACY_WORK_ITEM_PATH && scope_segments.len() != 1 {
        return None;
    }
    Some((scope_segments.join("/"), (*key).to_string()))
}

fn is_change_request_authority_of_project(canonical_key: &str, link: &ChangeRequestLink) -> bool {
    let identity_host = canonical_key.split('/').next().unwrap_or("");
    let (identity_host, _) = split_host_port(identity_host);
    let (link_host, _) = split_host_port(&link.host);
    identity_host.eq_ignore_ascii_case(&link_host)
        || canonical_repository_key(canonical_key).is_some()
            && canonical_repository_key(canonical_key)
                .unwrap()
                .starts_with("dev.azure.com/")
}

fn canonical_repository_path_pub(key: &str) -> String {
    // Port of `canonicalRepositoryPath` from @ortres/shared/git (lowercase + strip .git,
    // with Azure keys keeping their literal .git handled by callers' canonicalization).
    let lowered = key.to_lowercase();
    if is_azure_hostname(lowered.split('/').next().unwrap_or("")) {
        lowered
    } else {
        lowered.strip_suffix(".git").unwrap_or(&lowered).to_string()
    }
}

fn change_request_close_command_matches(input: &str) -> bool {
    // /\baz\s+repos\s+pr\s+update\b[^;&|]*--status[\s=]+["']?(?:completed|abandoned)\b/u
    let lower = input.to_lowercase();
    let words: Vec<&str> = lower.split_whitespace().collect();
    for window in words.windows(4) {
        if window[0] == "az" && window[1] == "repos" && window[2] == "pr" && window[3] == "update" {
            let after = &lower[lower.find("update").unwrap_or(0)..];
            if let Some(status_at) = after.find("--status") {
                let tail = after[status_at + "--status".len()..]
                    .trim_start_matches(['=', ' ', '\t', '"', '\'']);
                if tail.starts_with("completed") || tail.starts_with("abandoned") {
                    return true;
                }
            }
        }
    }
    false
}

pub fn is_change_request_reference(url: &str) -> bool {
    // CHANGE_REQUEST_REFERENCE with /i.
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let host_end = rest.find('/').unwrap_or(rest.len());
    let host = &rest[..host_end];
    let path = &rest[host_end..];
    let host_matches = if host.eq_ignore_ascii_case("dev.azure.com") {
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        segments.len() >= 3 && segments.contains(&"_git")
    } else if host.to_lowercase().ends_with(".visualstudio.com") {
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        segments.len() >= 3 && segments.contains(&"_git")
    } else {
        false
    };
    if !host_matches {
        return false;
    }
    // One leading segment may be omitted (org-less reference forms).
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let Some(git_at) = segments.iter().position(|segment| *segment == "_git") else {
        return false;
    };
    if git_at == 0 {
        return false;
    }
    segments.get(git_at + 2) == Some(&"pullrequest")
        && segments
            .get(git_at + 3)
            .is_some_and(|number| !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn definition_under_test() -> Definition {
        Definition::new()
    }

    // TS: "reads both hosted URL forms"
    #[test]
    fn reads_both_hosted_url_forms() {
        let definition = definition_under_test();
        let link = definition
            .parse_change_request_url(
                "https://dev.azure.com/acme/platform/_git/t3code/pullrequest/17",
            )
            .expect("link");
        assert_eq!(link.host, "dev.azure.com");
        assert_eq!(link.repository, "acme/platform/_git/t3code");
        assert_eq!(link.number, 17);
        assert_eq!(
            link.repository_url,
            "https://dev.azure.com/acme/platform/_git/t3code"
        );
        let legacy = definition
            .parse_change_request_url(
                "https://acme.visualstudio.com/platform/_git/t3code/pullrequest/17",
            )
            .expect("link");
        assert_eq!(legacy.host, "acme.visualstudio.com");
        assert_eq!(legacy.repository, "platform/_git/t3code");
        assert_eq!(legacy.number, 17);
    }

    // TS: "keeps Azure DevOps Server ports in the authority, on any hostname"
    #[test]
    fn keeps_server_ports_in_the_authority() {
        let definition = definition_under_test();
        let link = definition
            .parse_change_request_url(
                "https://GIT.CAFE:8443/tfs/Collection/Project/_git/Repo/pullrequest/123?view=files",
            )
            .expect("link");
        assert_eq!(link.host, "git.cafe");
        assert_eq!(link.authority.as_deref(), Some("git.cafe:8443"));
        assert_eq!(link.repository, "tfs/collection/project/_git/repo");
        assert_eq!(link.number, 123);
        assert_eq!(
            link.repository_url,
            "https://git.cafe:8443/tfs/Collection/Project/_git/Repo"
        );
        let no_port = definition
            .parse_change_request_url("https://scm.example.test/tfs/c/p/_git/r/pullrequest/1")
            .expect("link");
        assert_eq!(no_port.authority, None);
    }

    // TS: "claims nothing without the _git route or a valid number"
    #[test]
    fn claims_nothing_without_git_route_or_valid_number() {
        let definition = definition_under_test();
        for url in [
            "https://scm.example.test/tfs/Collection/Project/_git/Repo",
            "https://scm.example.test/tfs/Collection/Project/pullrequest/123",
            "https://scm.example.test/tfs/Collection/Project/_git/Repo/pullrequest/abc",
            "https://scm.example.test/tfs/Collection/Project/_git/Repo/pullrequest/0",
            "https://scm.example.test/tfs/Collection/Project/_git/Repo/pullrequest/9007199254740992",
        ] {
            assert_eq!(definition.parse_change_request_url(url), None, "{url}");
        }
    }

    // TS: "takes a pull request URL that leaves the project out as a checkout reference"
    #[test]
    fn takes_project_less_urls_as_checkout_references() {
        let definition = definition_under_test();
        for url in [
            "https://dev.azure.com/acme/_git/web/pullrequest/17",
            "https://acme.visualstudio.com/_git/web/pullrequest/17",
        ] {
            assert!(definition.is_change_request_reference(url), "{url}");
        }
        assert!(
            !definition
                .is_change_request_reference("https://dev.azure.com/_git/web/pullrequest/17")
        );
    }

    // TS: "builds a canonical browser URL from the remote ..."
    #[test]
    fn builds_canonical_browser_urls_from_remotes() {
        let definition = definition_under_test();
        for (host, repository) in [
            ("ssh.dev.azure.com", "v3/org/project/web"),
            ("org.visualstudio.com", "defaultcollection/project/_git/web"),
            ("dev.azure.com", "org/project/_git/web"),
        ] {
            assert_eq!(
                definition.change_request_url(host, repository, 42, None, None),
                "https://dev.azure.com/org/project/_git/web/pullrequest/42",
                "{host}/{repository}"
            );
        }
    }

    // TS: "keeps an Azure DevOps Server's HTTP origin and builds below a web URL"
    #[test]
    fn keeps_server_http_origin_and_builds_below_web_urls() {
        let definition = definition_under_test();
        assert_eq!(
            definition.change_request_url(
                "scm.example.test",
                "tfs/collection/project/_git/repo",
                124,
                Some("http://dummy:secret@scm.example.test:8080/tfs/Collection/Project/_git/Repo"),
                None,
            ),
            "http://scm.example.test:8080/tfs/collection/project/_git/repo/pullrequest/124"
        );
        assert_eq!(
            definition.change_request_url(
                "dev.azure.com",
                "acme/project/_git/web",
                43,
                None,
                Some("https://dev.azure.com/acme/project/_git/web"),
            ),
            "https://dev.azure.com/acme/project/_git/web/pullrequest/43"
        );
    }

    // TS: "matches browser references against the checkout ..."
    #[test]
    fn matches_browser_references_against_checkouts() {
        let definition = definition_under_test();
        let link = definition
            .parse_change_request_url("https://dev.azure.com/org-a/project/_git/web/pullrequest/42")
            .expect("link");
        for (canonical_key, remote_url) in [
            (
                "ssh.dev.azure.com/v3/org-a/project/web",
                "git@ssh.dev.azure.com:v3/org-a/project/web",
            ),
            (
                "vs-ssh.visualstudio.com/v3/org-a/project/web",
                "git@vs-ssh.visualstudio.com:v3/org-a/project/web",
            ),
            (
                "org-a.visualstudio.com/defaultcollection/project/_git/web",
                "https://org-a.visualstudio.com/DefaultCollection/Project/_git/Web",
            ),
            (
                "dev.azure.com/org-a/project/_git/web",
                "https://org-a@dev.azure.com/org-a/Project/_git/Web",
            ),
        ] {
            let _ = remote_url;
            assert!(
                definition.is_change_request_in_repository(canonical_key, &link),
                "{canonical_key}"
            );
            for repository in ["org-b/project/_git/web", "org-a/other-project/_git/web"] {
                let other = ChangeRequestLink {
                    repository: repository.to_string(),
                    ..link.clone()
                };
                assert!(
                    !definition.is_change_request_in_repository(canonical_key, &other),
                    "{canonical_key} {repository}"
                );
            }
        }
    }

    // TS: "recognises the SSH clone hosts as well as the web ones"
    #[test]
    fn recognises_ssh_clone_hosts() {
        let definition = definition_under_test();
        for hostname in [
            "ssh.dev.azure.com",
            "vs-ssh.visualstudio.com",
            "dev.azure.com",
        ] {
            let recognized = definition
                .recognize_remote(hostname, hostname)
                .expect("recognized");
            assert_eq!(recognized.kind, "azure-devops");
        }
        assert_eq!(
            definition.recognize_remote("azure.example", "azure.example"),
            None
        );
        assert!(is_azure_hostname("dev.azure.com"));
        assert!(is_azure_hostname("ssh.dev.azure.com"));
        assert!(is_azure_hostname("acme.visualstudio.com"));
        assert!(!is_azure_hostname("azure.example"));
    }

    // TS: "gives a repository the same key over SSH as over HTTPS" / "preserves a literal .git" / legacy keys
    #[test]
    fn repository_keys_match_across_transports() {
        assert_eq!(
            repository_key_from_remote("ssh.dev.azure.com/v3/T3Tools/Platform/T3Code").as_deref(),
            Some("dev.azure.com/T3Tools/Platform/_git/T3Code")
        );
        assert_eq!(
            repository_key_from_remote("dev.azure.com/acme/platform/_git/tool.git").as_deref(),
            Some("dev.azure.com/acme/platform/_git/tool.git")
        );
        assert_eq!(
            repository_key_from_remote("vs-ssh.visualstudio.com/v3/T3Tools/Platform/T3Code")
                .as_deref(),
            Some("T3Tools.visualstudio.com/Platform/_git/T3Code")
        );
        for key in [
            "ssh.dev.azure.com/v3/org/project/repo",
            "vs-ssh.visualstudio.com/v3/org/project/repo",
            "org.visualstudio.com/project/_git/repo",
            "org.visualstudio.com/defaultcollection/project/_git/repo",
            "dev.azure.com/org/project/_git/repo",
        ] {
            assert_eq!(
                canonical_repository_key(key).as_deref(),
                Some("dev.azure.com/org/project/_git/repo"),
                "{key}"
            );
        }
    }

    #[test]
    fn canonical_key_is_none_for_non_azure_hosts() {
        assert_eq!(canonical_repository_key("tfs.example/c/p/_git/r"), None);
    }

    // TS: "names a repository by its own name, not its project path" / percent-decoding
    #[test]
    fn repository_selector_names_the_repository() {
        let definition = definition_under_test();
        assert_eq!(
            definition
                .repository_selector("contoso/payments/_git/checkout", Some("checkout"))
                .as_deref(),
            Some("checkout")
        );
        assert_eq!(
            definition
                .repository_selector(
                    "contoso/payments%20(eu)/_git/checkout%20(eu)",
                    Some("checkout%20(eu)"),
                )
                .as_deref(),
            Some("checkout (eu)")
        );
    }

    // TS: "places work items in the project rather than the repository"
    #[test]
    fn places_work_items_in_the_project() {
        let definition = definition_under_test();
        assert_eq!(
            definition
                .issue_scope("acme/Web%20App/_git/web", None)
                .as_deref(),
            Some("acme/Web App")
        );
        assert_eq!(definition.issue_scope("web", None), None);
        assert_eq!(definition.issue_scope("acme/_git/web", None), None);
        assert_eq!(
            definition
                .issue_scope("acme/_git/Web", Some("dev.azure.com/acme/_git/web"))
                .as_deref(),
            Some("acme/Web")
        );
        assert_eq!(
            definition
                .issue_scope(
                    "Web%20App/_git/web",
                    Some("acme.visualstudio.com/web/_git/web")
                )
                .as_deref(),
            Some("Web App")
        );
        assert_eq!(
            definition
                .issue_scope("_git/Web", Some("acme.visualstudio.com/_git/web"))
                .as_deref(),
            Some("Web")
        );
        assert_eq!(
            definition
                .issue_scope(
                    "DefaultCollection/_git/Web",
                    Some("acme.visualstudio.com/defaultcollection/_git/web"),
                )
                .as_deref(),
            Some("Web")
        );
        assert_eq!(
            definition.issue_scope("_git/web", Some("dev.azure.com/_git/web")),
            None
        );

        let legacy = definition
            .parse_issue_url("https://acme.visualstudio.com/Web%20App/_workitems/edit/9")
            .expect("legacy link");
        assert_eq!(legacy.host, "acme.visualstudio.com");
        assert_eq!(legacy.scope, "web app");
        assert_eq!(
            legacy.scope_alias.as_deref(),
            Some("defaultcollection/web app")
        );
        assert_eq!(legacy.key, "9");

        let collected = definition
            .parse_issue_url(
                "https://acme.visualstudio.com/DefaultCollection/Web%20App/_workitems/edit/9",
            )
            .expect("collected link");
        assert_eq!(collected.scope, "defaultcollection/web app");
        assert_eq!(collected.scope_alias.as_deref(), Some("web app"));

        assert_eq!(
            definition.parse_issue_url("https://dev.azure.com/acme/_workitems/edit/9"),
            None
        );
    }

    #[test]
    fn checkout_helpers_follow_az_syntax() {
        let definition = definition_under_test();
        assert_eq!(
            definition.checkout_command(42),
            "az repos pr checkout --id 42"
        );
        assert_eq!(
            definition
                .checkout_command_argument("az repos pr checkout --id 42")
                .as_deref(),
            Some("42")
        );
        assert_eq!(checkout_command_id("--id=42").as_deref(), Some("42"));
        assert_eq!(checkout_command_id("-i 7").as_deref(), Some("7"));
        assert_eq!(checkout_command_id("42").as_deref(), Some("42"));
        assert!(
            definition.is_change_request_close_command("az repos pr update --status completed")
        );
        assert!(!definition.is_change_request_close_command("az repos pr update --title done"));
        assert_eq!(decode_url_path_segment("checkout%20(eu)"), "checkout (eu)");
        assert_eq!(decode_url_path_segment("%zz"), "%zz");
    }

    #[test]
    fn definition_identity_fields() {
        let definition = definition();
        assert_eq!(definition.kind, "azure-devops");
        assert_eq!(definition.label, "Azure DevOps");
        assert_eq!(definition.publish_description, "dev.azure.com");
        assert_eq!(definition.default_clone_transport, "ssh");
        assert!(definition.hard_line_breaks);
        let actions = Definition::new().change_request_actions();
        assert!(actions.contains("merge"));
        assert!(actions.contains("enable-auto-merge"));
        assert_eq!(Definition::new().publish_host(), "dev.azure.com");
    }
}
