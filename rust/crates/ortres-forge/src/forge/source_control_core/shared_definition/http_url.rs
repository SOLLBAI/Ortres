#![allow(dead_code)]

//! Port of `packages/source-control-core/src/shared/definition.ts` lines 730–971 (X910), with the
//! lines 570–729 declarations the registry calls. `SourceControlHost` is the part of the TS
//! `SourceControlDefinition` object that is behavior; its data half is `definition()`.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use ortres_shared::git_remote::{
    canonical_repository_path, normalize_git_remote_url, parse_git_remote_repository,
};
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Url;

use super::source_control_host_settings_schema::project_change_request_host;
use super::{
    ChangeRequestHostIdentity, ChangeRequestHostLocator, ChangeRequestTerminology, CommitLink,
    GitRemoteHost, IssueBinding, IssueLink, IssueScopeIdentity, ParsedChangeRequestUrl,
    RepositorySelectorIdentity, SourceControlDefinition, SourceControlMediaUrl,
};
use crate::scp_host::userless_scp_host;
use crate::server_source_control_provider::{RepositoryIdentity, SourceControlProviderInfo};

/// The behavior a host's definition contributes. A hook returning `None` from its default is a
/// hook the TS definition leaves out.
pub trait SourceControlHost: Send + Sync {
    fn definition(&self) -> &SourceControlDefinition;

    /// Matches a shell command that merges or closes a change request with this host's CLI.
    /// Absent for a host with no such CLI.
    fn change_request_close_command(&self) -> Option<&'static Regex> {
        None
    }

    fn parse_change_request_url(&self, url: &Url) -> Option<ParsedChangeRequestUrl>;

    fn change_request_url_from_reference_autolink(&self, url: &Url) -> Option<String> {
        let _ = url;
        None
    }

    fn recognize_remote(&self, remote: &GitRemoteHost) -> Option<SourceControlProviderInfo> {
        let _ = remote;
        None
    }

    fn parse_issue_url(&self, url: &Url, known: bool) -> Option<IssueLink> {
        let _ = (url, known);
        None
    }

    fn parse_commit_url(&self, url: &Url, known: bool) -> Option<CommitLink> {
        let _ = (url, known);
        None
    }

    fn repository_url_from_page(&self, url: &Url, known: bool) -> Option<String> {
        let _ = (url, known);
        None
    }

    fn canonical_repository_key(&self, key: &str) -> Option<String> {
        let _ = key;
        None
    }

    fn repository_key_from_remote(&self, key: &str) -> Option<String> {
        let _ = key;
        None
    }

    /// The outer `None` is a host without the hook.
    fn repository_selector(&self, identity: &RepositorySelectorIdentity) -> Option<Option<String>> {
        let _ = identity;
        None
    }

    /// The outer `None` is a host without the hook.
    fn issue_scope(&self, identity: &IssueScopeIdentity) -> Option<Option<String>> {
        let _ = identity;
        None
    }

    fn change_request_host(&self, identity: &ChangeRequestHostIdentity) -> Option<String> {
        let _ = identity;
        None
    }

    fn media_url(&self, url: &Url) -> Option<SourceControlMediaUrl> {
        let _ = url;
        None
    }

    /// `credentials.newTokenUrl`.
    fn new_token_url(&self, host: &str) -> Option<String> {
        let _ = host;
        None
    }
}

/// `SCP_REMOTE`.
static SCP_REMOTE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new("^[a-zA-Z0-9._-]+@([^:/]+):").ok());

/// A JavaScript `u` pattern without the `i` flag: `\b` knows only ASCII words, and `\s` takes
/// U+FEFF and not U+0085.
pub fn command_pattern(source: &str) -> Option<Regex> {
    let source = source
        .replace(r"\b", r"(?-u:\b)")
        .replace(r"\s", r"[\s\u{FEFF}--\u{85}]");
    Regex::new(&source).ok()
}

/// Null when the remote names no host, such as a local path.
pub fn parse_git_remote_host(remote_url: &str) -> Option<GitRemoteHost> {
    let trimmed = js_trim(remote_url);
    if trimmed.is_empty() {
        return None;
    }
    let scp_host = SCP_REMOTE
        .as_ref()
        .and_then(|regex| regex.captures(trimmed))
        .and_then(|captures| captures.get(1))
        .map(|group| group.as_str())
        .or_else(|| userless_scp_host(trimmed));
    let host = match scp_host {
        Some(host) => host.to_lowercase(),
        None => {
            let url = Url::parse(trimmed).ok()?;
            let hostname = url.host_str().unwrap_or_default();
            match url.port() {
                Some(port) if url.scheme() != "ssh" => format!("{hostname}:{port}"),
                _ => hostname.to_owned(),
            }
            .to_lowercase()
        }
    };
    let host = ortres_shared::git_remote::canonical_git_remote_host(&host).to_owned();
    if host.is_empty() {
        return None;
    }
    let hostname = Url::parse(&format!("https://{host}"))
        .ok()
        .and_then(|url| url.host_str().map(str::to_lowercase))
        .unwrap_or_else(|| strip_port(&host).to_lowercase());
    Some(GitRemoteHost {
        remote_url: trimmed.to_owned(),
        host,
        hostname,
    })
}

/// `host.replace(/:\d+$/u, "")`.
fn strip_port(host: &str) -> &str {
    match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    }
}

/// What a remote on a host no definition claims reads as.
pub fn unknown_remote_provider(remote: &GitRemoteHost) -> SourceControlProviderInfo {
    SourceControlProviderInfo {
        kind: "unknown".to_owned(),
        name: remote.host.clone(),
        base_url: format!("https://{}", remote.host),
    }
}

/// What `definition` alone makes of a remote, for a host's own code that asks only about itself.
pub fn recognize_remote_with(
    host: &dyn SourceControlHost,
    remote_url: &str,
) -> Option<SourceControlProviderInfo> {
    host.recognize_remote(&parse_git_remote_host(remote_url)?)
}

fn default_repository_selector(identity: Option<&RepositorySelectorIdentity>) -> Option<String> {
    let identity = identity?;
    if let Some(display_name) = identity
        .display_name
        .as_deref()
        .filter(|name| !name.is_empty())
    {
        return Some(display_name.to_owned());
    }
    match (identity.owner.as_deref(), identity.name.as_deref()) {
        (Some(owner), Some(name)) if !owner.is_empty() && !name.is_empty() => {
            Some(format!("{owner}/{name}"))
        }
        _ => None,
    }
}

/// `UNKNOWN_SOURCE_CONTROL_CLIENT`.
pub struct UnknownSourceControlClient(SourceControlDefinition);

pub fn unknown_source_control_client() -> UnknownSourceControlClient {
    UnknownSourceControlClient(SourceControlDefinition {
        kind: "unknown".to_owned(),
        label: "source control".to_owned(),
        picker_label: "source control".to_owned(),
        icon: None,
        search_keywords: None,
        credentials: None,
        change_request: ChangeRequestTerminology {
            short_label: "change request".to_owned(),
            short_label_with_article: "a change request".to_owned(),
            singular: "change request".to_owned(),
            plural: "change requests".to_owned(),
        },
        repository_path_hint: "URL".to_owned(),
        public_host: None,
        publish_description: "Your signed-in server".to_owned(),
    })
}

impl SourceControlHost for UnknownSourceControlClient {
    fn definition(&self) -> &SourceControlDefinition {
        &self.0
    }

    fn parse_change_request_url(&self, _url: &Url) -> Option<ParsedChangeRequestUrl> {
        None
    }
}

static UNKNOWN: LazyLock<UnknownSourceControlClient> = LazyLock::new(unknown_source_control_client);

pub struct ParsedChangeRequest<'a> {
    pub definition: &'a dyn SourceControlHost,
    pub link: ParsedChangeRequestUrl,
}

pub struct ParsedIssue<'a> {
    pub definition: &'a dyn SourceControlHost,
    pub link: IssueLink,
}

pub struct ParsedCommit<'a> {
    pub definition: &'a dyn SourceControlHost,
    pub link: CommitLink,
}

pub struct SourceControlMedia<'a> {
    pub definition: &'a dyn SourceControlHost,
    pub media: SourceControlMediaUrl,
}

pub trait HasKind {
    fn kind(&self) -> &str;
}

impl HasKind for SourceControlDefinition {
    fn kind(&self) -> &str {
        &self.kind
    }
}

impl HasKind for Arc<dyn SourceControlHost> {
    fn kind(&self) -> &str {
        &self.definition().kind
    }
}

/// `SourceControlDefinitionRegistry`.
pub struct SourceControlDefinitionRegistry {
    definitions: Vec<Arc<dyn SourceControlHost>>,
    claim_order: Vec<Arc<dyn SourceControlHost>>,
    recognition_order: Vec<Arc<dyn SourceControlHost>>,
}

/// `definitions` sets display order and the fallback for repositories with an unknown host.
/// Claim host-specific URL routes before hosts that accept them on any hostname.
/// Remote recognition needs a separate order because one hostname can carry several hosts' labels.
pub fn make_source_control_definition_registry(
    definitions: Vec<Arc<dyn SourceControlHost>>,
    claim_change_request_urls_first: &[String],
    recognize_remotes_in: &[String],
) -> Result<SourceControlDefinitionRegistry, String> {
    let mut seen = HashSet::new();
    for definition in &definitions {
        if !seen.insert(definition.kind().to_owned()) {
            return Err(format!(
                "Source control host '{}' is defined more than once.",
                definition.kind()
            ));
        }
    }
    let claim_order = in_order(&definitions, Some(claim_change_request_urls_first));
    let recognition_order = in_order(&definitions, Some(recognize_remotes_in));
    Ok(SourceControlDefinitionRegistry {
        definitions,
        claim_order,
        recognition_order,
    })
}

fn selector_of(identity: &IssueScopeIdentity) -> RepositorySelectorIdentity {
    RepositorySelectorIdentity {
        provider: identity.provider.clone(),
        display_name: identity.display_name.clone(),
        owner: identity.owner.clone(),
        name: identity.name.clone(),
    }
}

/// None for an identity stored before the key existed.
fn canonical_key(identity: &RepositoryIdentity) -> Option<String> {
    Some(&identity.canonical_key)
        .filter(|key| !key.is_empty())
        .cloned()
}

fn scope_identity(identity: &RepositoryIdentity) -> IssueScopeIdentity {
    IssueScopeIdentity {
        provider: identity.provider.clone(),
        display_name: identity.display_name.clone(),
        owner: identity.owner.clone(),
        name: identity.name.clone(),
        canonical_key: canonical_key(identity),
    }
}

fn host_identity(identity: &RepositoryIdentity) -> ChangeRequestHostIdentity {
    ChangeRequestHostIdentity {
        canonical_key: canonical_key(identity),
        locator: Some(ChangeRequestHostLocator {
            remote_url: identity.locator.remote_url.clone(),
        }),
        web_url: identity.web_url.clone(),
    }
}

fn key_host(canonical_key: &str) -> Option<String> {
    project_change_request_host(
        Some(&ChangeRequestHostIdentity {
            canonical_key: Some(canonical_key.to_owned()),
            locator: None,
            web_url: None,
        }),
        None,
    )
}

impl SourceControlDefinitionRegistry {
    pub fn definitions(&self) -> &[Arc<dyn SourceControlHost>] {
        &self.definitions
    }

    pub fn find(&self, kind: &str) -> Option<&dyn SourceControlHost> {
        self.definitions
            .iter()
            .find(|definition| definition.kind() == kind)
            .map(AsRef::as_ref)
    }

    pub fn get(&self, kind: Option<&str>) -> &dyn SourceControlHost {
        let found = match kind {
            None => self.definitions.first().map(AsRef::as_ref),
            Some(kind) => self.find(kind),
        };
        match found {
            Some(found) => found,
            None => &*UNKNOWN,
        }
    }

    pub fn find_by_public_host(&self, hostname: &str) -> Option<&dyn SourceControlHost> {
        let host = hostname.to_lowercase();
        self.definitions
            .iter()
            .find(|entry| entry.definition().public_host.as_deref() == Some(host.as_str()))
            .map(AsRef::as_ref)
    }

    /// The host whose `publicHost` is `hostname` or a parent domain of it, such as GitHub for
    /// `gist.github.com`: which host a link is on, not one T3 can read from.
    pub fn find_by_public_domain(&self, hostname: &str) -> Option<&dyn SourceControlHost> {
        let host = hostname.to_lowercase();
        self.definitions
            .iter()
            .find(|entry| {
                entry
                    .definition()
                    .public_host
                    .as_deref()
                    .is_some_and(|public| host == public || host.ends_with(&format!(".{public}")))
            })
            .map(AsRef::as_ref)
    }

    /// The first host, in registry order, that reads `url` as one of its change requests.
    pub fn parse_change_request_url(&self, value: &str) -> Option<ParsedChangeRequest<'_>> {
        let url = http_url(value)?;
        self.claim_order.iter().find_map(|definition| {
            definition
                .parse_change_request_url(&url)
                .map(|link| ParsedChangeRequest {
                    definition: definition.as_ref(),
                    link,
                })
        })
    }

    /// The claim order, or the one host `kind` names.
    fn asked(&self, kind: Option<&str>) -> Vec<&dyn SourceControlHost> {
        match kind {
            None => self.claim_order.iter().map(AsRef::as_ref).collect(),
            Some(kind) => self.find(kind).into_iter().collect(),
        }
    }

    pub fn parse_issue_url(&self, value: &str, kind: Option<&str>) -> Option<ParsedIssue<'_>> {
        let url = http_url(value)?;
        let known = kind.is_some_and(|kind| self.find(kind).is_some());
        self.asked(kind).into_iter().find_map(|definition| {
            definition
                .parse_issue_url(&url, known)
                .map(|link| ParsedIssue { definition, link })
        })
    }

    pub fn parse_commit_url(&self, value: &str, kind: Option<&str>) -> Option<ParsedCommit<'_>> {
        let url = http_url(value)?;
        let known = kind.is_some_and(|kind| self.find(kind).is_some());
        self.asked(kind).into_iter().find_map(|definition| {
            definition
                .parse_commit_url(&url, known)
                .map(|link| ParsedCommit { definition, link })
        })
    }

    pub fn find_by_change_request_url(&self, url: &str) -> Option<&dyn SourceControlHost> {
        self.parse_change_request_url(url)
            .map(|parsed| parsed.definition)
    }

    pub fn host_label_for_change_request_url(&self, url: &str) -> String {
        self.find_by_change_request_url(url)
            .map_or_else(|| "the host".to_owned(), |d| d.definition().label.clone())
    }

    pub fn is_same_change_request(&self, left: &str, right: &str) -> bool {
        let (Some(a), Some(b)) = (
            self.parse_change_request_url(left),
            self.parse_change_request_url(right),
        ) else {
            return false;
        };
        let (a, b) = (a.link, b.link);
        a.host == b.host
            && a.repository == b.repository
            && a.number == b.number
            && a.authority == b.authority
    }

    pub fn change_request_url_from_reference_autolink(&self, value: &str) -> Option<String> {
        let url = http_url(value)?;
        self.claim_order
            .iter()
            .find_map(|d| d.change_request_url_from_reference_autolink(&url))
    }

    /// The repository a page URL copied from a browser is in, such as a branch or file view.
    pub fn repository_url_from_page(&self, value: &str) -> Option<String> {
        let url = http_url(value)?;
        // A recognized host's paths are its own, so another host's any-host route never rewrites
        // them.
        let owner = parse_git_remote_host(value).and_then(|remote| {
            self.recognition_order
                .iter()
                .find(|d| d.recognize_remote(&remote).is_some())
        });
        if let Some(owner) = owner {
            return owner.repository_url_from_page(&url, true);
        }
        // Elsewhere a path ending in `.git` is already a clone URL, whatever routes it contains.
        let path = url.path();
        if path.strip_suffix('/').unwrap_or(path).ends_with(".git") {
            return None;
        }
        // On an unrecognized host, only rewrite when every route that matches agrees. A route that
        // answers with the page itself says it may already be the clone URL.
        let mut matches: Vec<String> = Vec::new();
        for definition in &self.claim_order {
            if let Some(found) = definition.repository_url_from_page(&url, false)
                && !matches.contains(&found)
            {
                matches.push(found);
            }
        }
        match matches.as_slice() {
            [only] if only != url.as_str() => Some(only.clone()),
            _ => None,
        }
    }

    /// The host a remote is on, from the first definition in recognition order that claims it, or
    /// an unknown host. Null when the remote names no host.
    pub fn recognize_remote(&self, remote_url: &str) -> Option<SourceControlProviderInfo> {
        let remote = parse_git_remote_host(remote_url)?;
        Some(
            self.recognition_order
                .iter()
                .find_map(|d| d.recognize_remote(&remote))
                .unwrap_or_else(|| unknown_remote_provider(&remote)),
        )
    }

    /// `normalizeGitRemoteUrl`, in the spelling the remote's host uses on the web.
    pub fn repository_key_from_remote(&self, remote_url: &str) -> String {
        let key = normalize_git_remote_url(remote_url);
        let Some(written) = parse_git_remote_repository(remote_url, true) else {
            return key;
        };
        let spelled = format!("{}/{}", written.host, written.path);
        self.definitions
            .iter()
            .find_map(|d| d.repository_key_from_remote(&spelled))
            .unwrap_or(key)
    }

    fn repository_key_owner(&self, written: &str) -> Option<(&dyn SourceControlHost, String)> {
        let key = canonical_key_path(written);
        self.definitions.iter().find_map(|definition| {
            definition
                .canonical_repository_key(&key)
                .map(|canonical| (definition.as_ref(), canonical))
        })
    }

    pub fn canonical_repository_key(&self, key: &str) -> String {
        self.repository_key_owner(key)
            .map_or_else(|| canonical_key_path(key), |(_, canonical)| canonical)
    }

    /// The host that has more than one spelling of `key`, if any does.
    pub fn find_by_repository_key(&self, key: &str) -> Option<&dyn SourceControlHost> {
        self.repository_key_owner(key)
            .map(|(definition, _)| definition)
    }

    pub fn repository_selector(
        &self,
        identity: Option<&RepositorySelectorIdentity>,
    ) -> Option<String> {
        if let Some(identity) = identity
            && let Some(provider) = identity.provider.as_deref()
            && let Some(selected) = self
                .find(provider)
                .and_then(|d| d.repository_selector(identity))
        {
            return selected;
        }
        default_repository_selector(identity)
    }

    /// Where the project's issues live: the host's `issueScope`, else its repository.
    pub fn issue_scope(&self, identity: Option<&IssueScopeIdentity>) -> Option<String> {
        let identity = identity?;
        if let Some(scope) = identity
            .provider
            .as_deref()
            .and_then(|provider| self.find(provider))
            .and_then(|d| d.issue_scope(identity))
        {
            return scope;
        }
        self.repository_selector(Some(&selector_of(identity)))
    }

    pub fn change_request_host(
        &self,
        identity: Option<&ChangeRequestHostIdentity>,
        kind: Option<&str>,
    ) -> Option<String> {
        kind.and_then(|kind| self.find(kind))
            .zip(identity)
            .and_then(|(d, identity)| d.change_request_host(identity))
            .or_else(|| project_change_request_host(identity, kind))
    }

    /// Every repository whose issues are the project's own: its primary one, then the fork its
    /// `origin` remote names when that is on the same host. Empty for a project with no host.
    pub fn issue_bindings(&self, identity: Option<&RepositoryIdentity>) -> Vec<IssueBinding> {
        let Some(identity) = identity else {
            return Vec::new();
        };
        let Some(tracker) = identity.provider.as_deref().filter(|t| *t != "unknown") else {
            return Vec::new();
        };
        let Some(scope) = self.issue_scope(Some(&scope_identity(identity))) else {
            return Vec::new();
        };
        let host = self
            .change_request_host(Some(&host_identity(identity)), Some(tracker))
            .unwrap_or_else(|| tracker.to_owned());
        let primary = IssueBinding {
            tracker: tracker.to_owned(),
            host: host.clone(),
            scope: scope.clone(),
        };
        let Some(origin) = &identity.origin else {
            return vec![primary];
        };
        // The origin keeps no provider or web URL, so it is read only on the primary's server.
        // Keys drop schemes and ports, so an HTTP origin must match the primary's remote, its web
        // address when the remote is SSH, else the issue host.
        let origin_url = origin.remote_url.as_deref().and_then(http_url);
        let primary_url = http_url(&identity.locator.remote_url)
            .or_else(|| identity.web_url.as_deref().and_then(http_url));
        let other_server = origin_url
            .as_ref()
            .is_some_and(|origin_url| match &primary_url {
                None => {
                    let hostname = origin_url.host_str().unwrap_or_default();
                    let authority = match origin_url.port() {
                        Some(port) => format!("{hostname}:{port}"),
                        None => hostname.to_owned(),
                    };
                    authority != host
                }
                Some(primary_url) => origin_url.origin() != primary_url.origin(),
            });
        if key_host(&origin.canonical_key) != key_host(&identity.canonical_key) || other_server {
            return vec![primary];
        }
        let origin_scope = self.issue_scope(Some(&IssueScopeIdentity {
            provider: Some(tracker.to_owned()),
            display_name: Some(origin.display_name.clone().unwrap_or_else(|| {
                origin
                    .canonical_key
                    .split('/')
                    .skip(1)
                    .collect::<Vec<_>>()
                    .join("/")
            })),
            owner: None,
            name: None,
            canonical_key: Some(origin.canonical_key.clone()),
        }));
        match origin_scope {
            Some(origin_scope) if origin_scope.to_lowercase() != scope.to_lowercase() => {
                let fork = IssueBinding {
                    tracker: tracker.to_owned(),
                    host,
                    scope: origin_scope,
                };
                vec![primary, fork]
            }
            _ => vec![primary],
        }
    }

    /// The first host, in registry order, that keeps `url` behind a credential.
    pub fn media_url(&self, value: &str) -> Option<SourceControlMedia<'_>> {
        let url = http_url(value)?;
        self.definitions.iter().find_map(|definition| {
            definition.media_url(&url).map(|media| SourceControlMedia {
                definition: definition.as_ref(),
                media,
            })
        })
    }
}

pub fn http_url(value: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(value).ok()?;
    if url.scheme() == "https" || url.scheme() == "http" {
        Some(url)
    } else {
        None
    }
}

pub fn in_order<T: Clone + HasKind>(definitions: &[T], first_kinds: Option<&[String]>) -> Vec<T> {
    let mut first: Vec<T> = Vec::new();
    for kind in first_kinds.unwrap_or_default() {
        if let Some(definition) = definitions.iter().find(|entry| entry.kind() == kind) {
            first.push(definition.clone());
        }
    }
    let mut ordered = first.clone();
    for definition in definitions {
        if !first.iter().any(|entry| entry.kind() == definition.kind()) {
            ordered.push(definition.clone());
        }
    }
    ordered
}

pub fn canonical_key_path(key: &str) -> String {
    match key.find('/') {
        None => key.to_owned(),
        Some(slash) => format!(
            "{}/{}",
            &key[..slash],
            canonical_repository_path(&key[slash + 1..])
        ),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn make_definition(kind: &str) -> SourceControlDefinition {
        SourceControlDefinition {
            kind: kind.to_owned(),
            label: kind.to_owned(),
            picker_label: kind.to_owned(),
            icon: None,
            search_keywords: None,
            credentials: None,
            change_request: ChangeRequestTerminology {
                short_label: "PR".to_owned(),
                short_label_with_article: "a PR".to_owned(),
                singular: "pull request".to_owned(),
                plural: "pull requests".to_owned(),
            },
            repository_path_hint: "owner/repo".to_owned(),
            public_host: None,
            publish_description: String::new(),
        }
    }

    #[test]
    fn http_url_accepts_only_http_and_https() {
        assert_eq!(
            http_url("https://github.com/owner/repo/pull/12")
                .map(|url| url.to_string())
                .as_deref(),
            Some("https://github.com/owner/repo/pull/12")
        );
        assert!(http_url("http://example.com/a").is_some());
        assert!(http_url("ssh://github.com/owner/repo").is_none());
        assert!(http_url("not a url").is_none());
    }

    #[test]
    fn in_order_puts_requested_kinds_first_and_keeps_the_rest() {
        let definitions = vec![
            make_definition("github"),
            make_definition("gitlab"),
            make_definition("forgejo"),
        ];
        let ordered = in_order(
            &definitions,
            Some(&["forgejo".to_owned(), "github".to_owned()]),
        );
        let kinds: Vec<&str> = ordered.iter().map(|entry| entry.kind.as_str()).collect();
        assert_eq!(kinds, vec!["forgejo", "github", "gitlab"]);
        let unchanged_order = in_order(&definitions, None);
        let unchanged: Vec<&str> = unchanged_order
            .iter()
            .map(|entry| entry.kind.as_str())
            .collect();
        assert_eq!(unchanged, vec!["github", "gitlab", "forgejo"]);
    }

    #[test]
    fn canonical_key_path_canonicalizes_the_repository_side_only() {
        assert_eq!(
            canonical_key_path("github.com/Owner/Repo.git"),
            "github.com/owner/repo.git"
        );
        assert_eq!(canonical_key_path("no-slash"), "no-slash");
        assert_eq!(
            canonical_key_path("host.example/Group/Sub/Repo"),
            "host.example/group/sub/repo"
        );
    }
}
