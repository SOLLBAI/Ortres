#![allow(dead_code)]

//! Port of `packages/source-control-definitions/src/registry.ts`, with the registry-facing hooks of
//! each forge's `definition` (and GitHub's `mediaUrl` from `shared/gitHubMedia.ts`).

use std::sync::{Arc, LazyLock};

use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Url;

use crate::forge::source_control_azure_devops::shared_definition as azure;
use crate::forge::source_control_azure_devops::shared_icon as azure_icon;
use crate::forge::source_control_bitbucket::shared_definition as bitbucket;
use crate::forge::source_control_bitbucket::shared_icon as bitbucket_icon;
use crate::forge::source_control_core::shared_definition::http_url::{
    SourceControlDefinitionRegistry, SourceControlHost, make_source_control_definition_registry,
};
use crate::forge::source_control_core::shared_definition::source_control_host_settings_schema::{
    parse_change_request_path, parse_commit_path, parse_issue_path, repository_url_from_page_path,
};
use crate::forge::source_control_core::shared_definition::{
    ChangeRequestHostIdentity, ChangeRequestTerminology, CommitLink, GitRemoteHost, IssueLink,
    IssueScopeIdentity, ParsedChangeRequestUrl, RepositorySelectorIdentity, SourceControlAppSignIn,
    SourceControlDefinition, SourceControlHostCredentials, SourceControlIcon,
    SourceControlIconPaint, SourceControlIconPath, SourceControlMediaUrl,
};
use crate::forge::source_control_cursor_origin::shared_definition as cursor;
use crate::forge::source_control_cursor_origin::shared_icon as cursor_icon;
use crate::forge::source_control_forgejo::shared_definition as forgejo;
use crate::forge::source_control_forgejo::shared_icon as forgejo_icon;
use crate::forge::source_control_gitcafe::shared_definition as gitcafe;
use crate::forge::source_control_gitcafe::shared_icon as gitcafe_icon;
use crate::forge::source_control_github::shared_definition as github;
use crate::forge::source_control_github::shared_icon as github_icon;
use crate::forge::source_control_gitlab::shared_definition as gitlab;
use crate::forge::source_control_gitlab::shared_icon as gitlab_icon;
use crate::forge::source_control_tanstack_source::shared_definition as tanstack;
use crate::forge::source_control_tanstack_source::shared_icon as tanstack_icon;
use crate::server_source_control_provider::SourceControlProviderInfo;

#[allow(unused_imports)]
pub use crate::forge::source_control_gitcafe::shared_definition::canonicalize_pull_request_url as canonicalize_git_cafe_pull_request_url;

macro_rules! route {
    ($name:ident, $pattern:literal) => {
        static $name: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new($pattern).ok());
    };
}

route!(
    GITHUB_CHANGE_REQUEST,
    r"^/([^/]+/[^/]+)/pull/([0-9]+)(?:/|$)"
);
route!(
    GITHUB_COMMIT,
    r"(?i)^/([^/]+/[^/]+)/(?:commit|pull/[0-9]+/commits)/([0-9a-f]+)/?$"
);
route!(GITHUB_ISSUE, r"^/([^/]+/[^/]+)/issues/([0-9]+)(?:/|$)");
route!(GITHUB_PAGE, r"^/([^/]+/[^/]+)/(?:tree|blob)/[^/]");
route!(
    GITLAB_CHANGE_REQUEST,
    r"^/([^/]+(?:/[^/]+)+)/-/merge_requests/([0-9]+)(?:/|$)"
);
route!(
    GITLAB_COMMIT,
    r"(?i)^/([^/]+(?:/[^/]+)+)/-/commit/([0-9a-f]+)/?$"
);
route!(
    GITLAB_ISSUE,
    r"^/([^/]+(?:/[^/]+)+)/-/(?:issues|work_items)/([0-9]+)(?:/|$)"
);
route!(GITLAB_PAGE, r"^/([^/]+(?:/[^/]+)+?)/-/");
route!(
    FORGEJO_CHANGE_REQUEST,
    r"^/([^/]+(?:/[^/]+)+)/pulls/([0-9]+)(?:/|$)"
);
route!(
    FORGEJO_COMMIT,
    r"(?i)^/([^/]+(?:/[^/]+)+)/commit/([0-9a-f]+)/?$"
);
route!(
    FORGEJO_ISSUE,
    r"^/([^/]+(?:/[^/]+)+)/issues/([0-9]+)(?:/|$)"
);
route!(
    FORGEJO_PAGE,
    r"^/([^/]+(?:/[^/]+)+?)/src/(?:branch|tag|commit)/[^/]"
);
route!(
    BITBUCKET_CHANGE_REQUEST,
    r"^/([^/]+/[^/]+)/pull-requests/([0-9]+)(?:/|$)"
);
route!(
    BITBUCKET_COMMIT,
    r"(?i)^/([^/]+/[^/]+)/commits/([0-9a-f]+)/?$"
);
route!(BITBUCKET_PAGE, r"^/([^/]+/[^/]+)/src/[^/]");
route!(
    CURSOR_CHANGE_REQUEST,
    r"^/codebase/([^/]+/[^/]+)/pull/([0-9]+)(?:/|$)"
);
route!(
    GITCAFE_CHANGE_REQUEST,
    r"^/([^/]+/[^/]+)/pulls?/([0-9]+)(?:/|$)"
);
route!(GITCAFE_COMMIT, r"(?i)^/([^/]+/[^/]+)/commit/([0-9a-f]+)/?$");
route!(GITCAFE_PAGE, r"^/([^/]+/[^/]+)/(?:tree|blob)/[^/]");
route!(
    TANSTACK_CHANGE_REQUEST,
    r"^/(?:@|%40)?([^/@%]+/[^/]+)/pull/([0-9]+)(?:/|$)"
);
route!(
    TANSTACK_ISSUE,
    r"^/(?:@|%40)?([^/@%]+/[^/]+)/issues/([0-9]+)(?:/|$)"
);
route!(
    TANSTACK_COMMIT,
    r"(?i)^/(?:@|%40)?([^/@%]+/[^/]+)/commit/([0-9a-f]+)/?$"
);
route!(TANSTACK_PAGE, r"^/(@[^/@]+/[^/]+)/(?:tree|blob)/[^/]");
route!(
    AZURE_CHANGE_REQUEST,
    r"^/((?:[^/]+/)*_git/[^/]+)/pullrequest/([0-9]+)(?:/|$)"
);
route!(
    AZURE_COMMIT,
    r"(?i)^/((?:[^/]+/)*_git/[^/]+)/commit/([0-9a-f]+)/?$"
);
route!(
    AZURE_WORK_ITEM,
    r"^/([^/]+/[^/]+)/_workitems/edit/([0-9]+)(?:/|$)"
);
route!(
    AZURE_LEGACY_WORK_ITEM,
    r"^/([^/]+)/_workitems/edit/([0-9]+)(?:/|$)"
);
route!(DEFAULT_COLLECTION, r"^defaultcollection/([^/]+)$");

type Route = LazyLock<Option<Regex>>;

fn change_request(url: &Url, route: &Route) -> Option<ParsedChangeRequestUrl> {
    parse_change_request_path(url, route.as_ref()?)
}

fn commit(url: &Url, route: &Route) -> Option<CommitLink> {
    parse_commit_path(url, route.as_ref()?)
}

fn issue(url: &Url, route: &Route) -> Option<IssueLink> {
    parse_issue_path(url, route.as_ref()?)
}

fn page(url: &Url, route: &Route) -> Option<String> {
    repository_url_from_page_path(url, route.as_ref()?)
}

fn hostname(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_lowercase()
}

/// `url.host`.
fn url_host(url: &Url) -> String {
    let name = hostname(url);
    match url.port() {
        Some(port) => format!("{name}:{port}"),
        None => name,
    }
}

fn web_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

fn provider(kind: &str, name: &str, base_url: String) -> SourceControlProviderInfo {
    SourceControlProviderInfo {
        kind: kind.to_owned(),
        name: name.to_owned(),
        base_url,
    }
}

fn pull_request_terminology() -> ChangeRequestTerminology {
    ChangeRequestTerminology {
        short_label: "PR".to_owned(),
        short_label_with_article: "a PR".to_owned(),
        singular: "pull request".to_owned(),
        plural: "pull requests".to_owned(),
    }
}

fn json_icon(value: &serde_json::Value) -> Option<SourceControlIcon> {
    serde_json::from_value(value.clone()).ok()
}

fn flat_icon<'a>(
    view_box: &str,
    paths: impl Iterator<Item = (&'a str, Option<&'a str>)>,
) -> Option<SourceControlIcon> {
    Some(SourceControlIcon {
        view_box: view_box.to_owned(),
        gradients: None,
        paths: paths
            .map(|(d, fill)| SourceControlIconPath {
                d: d.to_owned(),
                fill: fill.map(|fill| SourceControlIconPaint::Color(fill.to_owned())),
                fill_rule: None,
                fill_opacity: None,
                stroke: None,
                stroke_width: None,
            })
            .collect(),
    })
}

struct GitHub(SourceControlDefinition);
struct CursorOrigin(SourceControlDefinition);
struct GitLab(SourceControlDefinition);
struct GitCafe(SourceControlDefinition);
struct TanStack(SourceControlDefinition);
struct Forgejo(SourceControlDefinition);
struct Bitbucket(SourceControlDefinition);
struct AzureDevOps(SourceControlDefinition);

fn github_host() -> GitHub {
    let data = github::definition();
    let sign_in = github::app_sign_in();
    let mut host = GitHub(SourceControlDefinition {
        kind: data.kind,
        label: data.label,
        picker_label: data.picker_label,
        icon: json_icon(&github_icon::icon),
        search_keywords: Some(data.search_keywords),
        credentials: None,
        change_request: pull_request_terminology(),
        repository_path_hint: data.repository_path_hint,
        public_host: Some(data.public_host),
        publish_description: data.publish_description,
    });
    host.0.credentials = Some(SourceControlHostCredentials {
        cli_name: "gh".to_owned(),
        cli_label: "GitHub CLI".to_owned(),
        login_command: "gh auth login".to_owned(),
        token_env_var: "GH_TOKEN".to_owned(),
        token_access: "read and write access to pull requests and contents".to_owned(),
        new_token_url: host.new_token_url("github.com").unwrap_or_default(),
        app_sign_in: Some(SourceControlAppSignIn {
            app_name: sign_in.app_name,
            hosts: sign_in.hosts,
            install_url: sign_in.install_url,
            revoke_url: sign_in.revoke_url,
        }),
    });
    host
}

/// `GITHUB_CREDENTIALED_MEDIA_HOSTS` beyond the web hosts.
const RAW_HOST: &str = "raw.githubusercontent.com";
const LFS_HOST: &str = "media.githubusercontent.com";
route!(
    ATTACHMENT_PATH,
    r"^/user-attachments/assets/[A-Za-z0-9_-]+$"
);
route!(
    LEGACY_ATTACHMENT_PATH,
    r"^/[^/]+/[^/]+/assets/[0-9]+/[A-Za-z0-9_-]+$"
);
route!(REPOSITORY_FILE, r"^/([^/]+)/([^/]+)/(?:raw|blob)/(.*[^/])$");
route!(COMMIT_SHA, r"^[0-9a-f]{40}$");

fn matches(route: &Route, text: &str) -> bool {
    route.as_ref().is_some_and(|route| route.is_match(text))
}

fn media(fetch_url: String, kind: Option<&str>, immutable: bool) -> SourceControlMediaUrl {
    let segment = Url::parse(&fetch_url)
        .ok()
        .and_then(|url| url.path().rsplit('/').next().map(str::to_owned))
        .unwrap_or_default();
    let name: String = azure::decode_url_path_segment(&segment)
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\\' | '/'))
        .collect();
    SourceControlMediaUrl {
        fetch_url,
        file_name: if name.is_empty() {
            "github-media".to_owned()
        } else {
            name
        },
        kind: kind.map(str::to_owned),
        immutable: immutable.then_some(true),
    }
}

/// A branch or tag can move; a raw file is fixed only when read at a full commit SHA.
fn raw_file(fetch_url: String) -> SourceControlMediaUrl {
    let reference = Url::parse(&fetch_url)
        .ok()
        .and_then(|url| url.path().split('/').nth(3).map(str::to_owned))
        .unwrap_or_default();
    let immutable = matches(&COMMIT_SHA, &reference);
    media(fetch_url, None, immutable)
}

/// `gitHubMediaUrl`.
fn git_hub_media_url(url: &Url) -> Option<SourceControlMediaUrl> {
    if url.scheme() != "https" {
        return None;
    }
    let host = hostname(url);
    let search = url
        .query()
        .filter(|query| !query.is_empty())
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let path = url.path();
    if host == RAW_HOST {
        return Some(raw_file(format!("https://{host}{path}{search}")));
    }
    if host == LFS_HOST {
        return Some(media(format!("https://{host}{path}{search}"), None, false));
    }
    if host != "github.com" && host != "www.github.com" {
        return None;
    }
    // GitHub links an uploaded video bare, with no extension, and an image as markdown.
    if matches(&ATTACHMENT_PATH, path) {
        return Some(media(
            format!("https://github.com{path}"),
            Some("video"),
            true,
        ));
    }
    if matches(&LEGACY_ATTACHMENT_PATH, path) {
        return Some(media(format!("https://github.com{path}"), None, true));
    }
    let file = REPOSITORY_FILE.as_ref()?.captures(path)?;
    Some(raw_file(format!(
        "https://{RAW_HOST}/{}/{}/{}",
        &file[1], &file[2], &file[3]
    )))
}

impl SourceControlHost for GitHub {
    fn definition(&self) -> &SourceControlDefinition {
        &self.0
    }

    fn change_request_close_command(&self) -> Option<&'static Regex> {
        github::CHANGE_REQUEST_CLOSE_COMMAND.as_ref()
    }

    fn parse_change_request_url(&self, url: &Url) -> Option<ParsedChangeRequestUrl> {
        change_request(url, &GITHUB_CHANGE_REQUEST)
    }

    fn parse_commit_url(&self, url: &Url, known: bool) -> Option<CommitLink> {
        (known || github::is_git_hub_host(&hostname(url)))
            .then(|| commit(url, &GITHUB_COMMIT))
            .flatten()
    }

    fn parse_issue_url(&self, url: &Url, known: bool) -> Option<IssueLink> {
        (known || github::is_git_hub_host(&hostname(url)))
            .then(|| issue(url, &GITHUB_ISSUE))
            .flatten()
    }

    fn repository_url_from_page(&self, url: &Url, _known: bool) -> Option<String> {
        github::is_git_hub_host(&hostname(url))
            .then(|| page(url, &GITHUB_PAGE))
            .flatten()
    }

    fn change_request_url_from_reference_autolink(&self, url: &Url) -> Option<String> {
        if !github::is_git_hub_host(&hostname(url)) {
            return None;
        }
        let found = GITHUB_ISSUE.as_ref()?.captures(url.path())?;
        let mut candidate = url.clone();
        candidate.set_path(&format!("/{}/pull/{}", &found[1], &found[2]));
        Some(candidate.to_string())
    }

    fn recognize_remote(&self, remote: &GitRemoteHost) -> Option<SourceControlProviderInfo> {
        github::is_git_hub_host(&remote.hostname).then(|| {
            provider(
                &self.0.kind,
                if remote.hostname == "github.com" {
                    "GitHub"
                } else {
                    "GitHub Self-Hosted"
                },
                format!("https://{}", remote.host),
            )
        })
    }

    fn media_url(&self, url: &Url) -> Option<SourceControlMediaUrl> {
        git_hub_media_url(url)
    }

    fn new_token_url(&self, host: &str) -> Option<String> {
        Some(format!(
            "https://{host}/settings/personal-access-tokens/new"
        ))
    }
}

fn cursor_host() -> CursorOrigin {
    let data = cursor::definition();
    CursorOrigin(SourceControlDefinition {
        kind: data.kind,
        label: data.label,
        picker_label: data.picker_label,
        icon: flat_icon(
            cursor_icon::icon.view_box,
            cursor_icon::icon.paths.iter().map(|p| (p.d, p.fill)),
        ),
        search_keywords: Some(data.search_keywords),
        credentials: None,
        change_request: pull_request_terminology(),
        repository_path_hint: data.repository_path_hint,
        public_host: Some(data.public_host),
        publish_description: data.publish_description,
    })
}

const CURSOR_GIT_HOST: &str = "origin.cursor.com";
const CURSOR_WEB_BASE_URL: &str = "https://cursor.com/codebase";

impl SourceControlHost for CursorOrigin {
    fn definition(&self) -> &SourceControlDefinition {
        &self.0
    }

    fn change_request_close_command(&self) -> Option<&'static Regex> {
        cursor::CHANGE_REQUEST_CLOSE_COMMAND.as_ref()
    }

    fn parse_change_request_url(&self, url: &Url) -> Option<ParsedChangeRequestUrl> {
        let name = hostname(url);
        if !matches!(url.scheme(), "http" | "https")
            || (name != "cursor.com" && name != "www.cursor.com")
        {
            return None;
        }
        let found = CURSOR_CHANGE_REQUEST.as_ref()?.captures(url.path())?;
        let repository = &found[1];
        let number = found[2]
            .parse::<u64>()
            .ok()
            .filter(|n| (1..=9_007_199_254_740_991).contains(n))?;
        Some(ParsedChangeRequestUrl {
            host: CURSOR_GIT_HOST.to_owned(),
            repository: repository.to_lowercase(),
            number,
            authority: None,
            repository_url: format!("{CURSOR_WEB_BASE_URL}/{repository}"),
        })
    }

    fn recognize_remote(&self, remote: &GitRemoteHost) -> Option<SourceControlProviderInfo> {
        (remote.hostname == CURSOR_GIT_HOST).then(|| {
            provider(
                &self.0.kind,
                "Cursor Origin",
                CURSOR_WEB_BASE_URL.to_owned(),
            )
        })
    }
}

fn gitlab_host() -> GitLab {
    let data = gitlab::definition();
    GitLab(SourceControlDefinition {
        kind: data.kind,
        label: data.label,
        picker_label: data.picker_label,
        icon: flat_icon(
            gitlab_icon::icon.view_box,
            gitlab_icon::icon.paths.iter().map(|p| (p.d, p.fill)),
        ),
        search_keywords: None,
        credentials: None,
        change_request: ChangeRequestTerminology {
            short_label: "MR".to_owned(),
            short_label_with_article: "an MR".to_owned(),
            singular: "merge request".to_owned(),
            plural: "merge requests".to_owned(),
        },
        repository_path_hint: data.repository_path_hint,
        public_host: Some(data.public_host),
        publish_description: data.publish_description,
    })
}

impl SourceControlHost for GitLab {
    fn definition(&self) -> &SourceControlDefinition {
        &self.0
    }

    fn change_request_close_command(&self) -> Option<&'static Regex> {
        gitlab::CHANGE_REQUEST_CLOSE_COMMAND.as_ref()
    }

    fn parse_change_request_url(&self, url: &Url) -> Option<ParsedChangeRequestUrl> {
        change_request(url, &GITLAB_CHANGE_REQUEST)
    }

    fn parse_issue_url(&self, url: &Url, _known: bool) -> Option<IssueLink> {
        issue(url, &GITLAB_ISSUE)
    }

    fn parse_commit_url(&self, url: &Url, _known: bool) -> Option<CommitLink> {
        commit(url, &GITLAB_COMMIT)
    }

    fn repository_url_from_page(&self, url: &Url, _known: bool) -> Option<String> {
        page(url, &GITLAB_PAGE)
    }

    fn change_request_url_from_reference_autolink(&self, url: &Url) -> Option<String> {
        matches(&GITLAB_CHANGE_REQUEST, url.path()).then(|| url.to_string())
    }

    fn recognize_remote(&self, remote: &GitRemoteHost) -> Option<SourceControlProviderInfo> {
        let name = remote.hostname.as_str();
        (name == "gitlab.com" || name.split('.').any(|label| label == "gitlab")).then(|| {
            provider(
                &self.0.kind,
                if name == "gitlab.com" {
                    "GitLab"
                } else {
                    "GitLab Self-Hosted"
                },
                format!("https://{}", remote.host),
            )
        })
    }
}

fn gitcafe_host() -> GitCafe {
    let data = gitcafe::definition();
    GitCafe(SourceControlDefinition {
        kind: data.kind,
        label: data.label,
        picker_label: data.picker_label,
        icon: flat_icon(
            gitcafe_icon::icon.view_box,
            gitcafe_icon::icon.paths.iter().map(|p| (p.d, p.fill)),
        ),
        search_keywords: None,
        credentials: None,
        change_request: pull_request_terminology(),
        repository_path_hint: data.repository_path_hint,
        public_host: Some(data.public_host),
        publish_description: data.publish_description,
    })
}

fn is_git_cafe_host(name: &str) -> bool {
    name == "git.cafe" || name == "staging.git.cafe"
}

impl SourceControlHost for GitCafe {
    fn definition(&self) -> &SourceControlDefinition {
        &self.0
    }

    fn change_request_close_command(&self) -> Option<&'static Regex> {
        gitcafe::CHANGE_REQUEST_CLOSE_COMMAND.as_ref()
    }

    fn parse_change_request_url(&self, url: &Url) -> Option<ParsedChangeRequestUrl> {
        is_git_cafe_host(&hostname(url))
            .then(|| change_request(url, &GITCAFE_CHANGE_REQUEST))
            .flatten()
    }

    fn parse_commit_url(&self, url: &Url, _known: bool) -> Option<CommitLink> {
        is_git_cafe_host(&hostname(url))
            .then(|| commit(url, &GITCAFE_COMMIT))
            .flatten()
    }

    fn repository_url_from_page(&self, url: &Url, _known: bool) -> Option<String> {
        is_git_cafe_host(&hostname(url))
            .then(|| page(url, &GITCAFE_PAGE))
            .flatten()
    }

    fn recognize_remote(&self, remote: &GitRemoteHost) -> Option<SourceControlProviderInfo> {
        is_git_cafe_host(&remote.hostname).then(|| {
            provider(
                &self.0.kind,
                "GitCafe",
                format!("https://{}", remote.hostname),
            )
        })
    }
}

fn tanstack_host() -> TanStack {
    let data = tanstack::definition();
    let mut host = TanStack(SourceControlDefinition {
        kind: data.kind,
        label: data.label,
        picker_label: data.picker_label,
        icon: json_icon(&tanstack_icon::icon),
        search_keywords: Some(data.search_keywords),
        credentials: None,
        change_request: pull_request_terminology(),
        repository_path_hint: data.repository_path_hint,
        public_host: Some(data.public_host),
        publish_description: data.publish_description,
    });
    host.0.credentials = Some(SourceControlHostCredentials {
        cli_name: "src".to_owned(),
        cli_label: "TanStack Source CLI".to_owned(),
        login_command: "src auth login --web".to_owned(),
        token_env_var: "SRC_TOKEN".to_owned(),
        token_access: "read and write access to repositories, issues and pull requests".to_owned(),
        new_token_url: host
            .new_token_url("source.tanstack.com")
            .unwrap_or_default(),
        app_sign_in: None,
    });
    host
}

impl SourceControlHost for TanStack {
    fn definition(&self) -> &SourceControlDefinition {
        &self.0
    }

    fn change_request_close_command(&self) -> Option<&'static Regex> {
        tanstack::CHANGE_REQUEST_CLOSE_COMMAND.as_ref()
    }

    fn parse_change_request_url(&self, url: &Url) -> Option<ParsedChangeRequestUrl> {
        if !tanstack::is_tan_stack_source_host(&hostname(url)) {
            return None;
        }
        let mut link = change_request(url, &TANSTACK_CHANGE_REQUEST)?;
        let found = TANSTACK_CHANGE_REQUEST.as_ref()?.captures(url.path())?;
        link.repository_url = format!("{}/@{}", url.origin().ascii_serialization(), &found[1]);
        Some(link)
    }

    fn parse_issue_url(&self, url: &Url, _known: bool) -> Option<IssueLink> {
        tanstack::is_tan_stack_source_host(&hostname(url))
            .then(|| issue(url, &TANSTACK_ISSUE))
            .flatten()
    }

    fn parse_commit_url(&self, url: &Url, _known: bool) -> Option<CommitLink> {
        tanstack::is_tan_stack_source_host(&hostname(url))
            .then(|| commit(url, &TANSTACK_COMMIT))
            .flatten()
    }

    fn repository_url_from_page(&self, url: &Url, _known: bool) -> Option<String> {
        tanstack::is_tan_stack_source_host(&hostname(url))
            .then(|| page(url, &TANSTACK_PAGE))
            .flatten()
    }

    fn canonical_repository_key(&self, key: &str) -> Option<String> {
        tanstack::canonical_repository_key(key)
    }

    fn repository_key_from_remote(&self, key: &str) -> Option<String> {
        tanstack::repository_key_from_remote(key)
    }

    fn recognize_remote(&self, remote: &GitRemoteHost) -> Option<SourceControlProviderInfo> {
        tanstack::is_tan_stack_source_host(&remote.hostname).then(|| {
            provider(
                &self.0.kind,
                "TanStack Source",
                "https://source.tanstack.com".to_owned(),
            )
        })
    }

    fn new_token_url(&self, host: &str) -> Option<String> {
        Some(format!("https://{host}/settings/tokens"))
    }
}

fn forgejo_host() -> Forgejo {
    let data = forgejo::definition();
    Forgejo(SourceControlDefinition {
        kind: data.kind,
        label: data.label,
        picker_label: data.picker_label,
        icon: json_icon(&forgejo_icon::ICON),
        search_keywords: Some(data.search_keywords),
        credentials: None,
        change_request: pull_request_terminology(),
        repository_path_hint: data.repository_path_hint,
        public_host: Some(data.public_host),
        publish_description: data.publish_description,
    })
}

impl SourceControlHost for Forgejo {
    fn definition(&self) -> &SourceControlDefinition {
        &self.0
    }

    fn change_request_close_command(&self) -> Option<&'static Regex> {
        forgejo::CHANGE_REQUEST_CLOSE_COMMAND.as_ref()
    }

    fn parse_change_request_url(&self, url: &Url) -> Option<ParsedChangeRequestUrl> {
        let mut link = change_request(url, &FORGEJO_CHANGE_REQUEST)?;
        link.authority = Some(url_host(url));
        Some(link)
    }

    fn parse_issue_url(&self, url: &Url, known: bool) -> Option<IssueLink> {
        (known || forgejo::is_forgejo_host(&hostname(url)))
            .then(|| issue(url, &FORGEJO_ISSUE))
            .flatten()
    }

    fn parse_commit_url(&self, url: &Url, _known: bool) -> Option<CommitLink> {
        commit(url, &FORGEJO_COMMIT)
    }

    fn repository_url_from_page(&self, url: &Url, known: bool) -> Option<String> {
        let path = url.path();
        if path.strip_suffix('/').unwrap_or(path).ends_with(".git") {
            return None;
        }
        let repository_url = page(url, &FORGEJO_PAGE)?;
        Some(if known {
            repository_url
        } else {
            url.to_string()
        })
    }

    fn recognize_remote(&self, remote: &GitRemoteHost) -> Option<SourceControlProviderInfo> {
        if !forgejo::is_forgejo_host(&remote.hostname) {
            return None;
        }
        let base_url = match web_url(&remote.remote_url) {
            Some(url) => url.origin().ascii_serialization(),
            None => format!("https://{}", remote.host),
        };
        Some(provider(&self.0.kind, "Forgejo", base_url))
    }

    fn change_request_host(&self, identity: &ChangeRequestHostIdentity) -> Option<String> {
        if let Some(web) = identity.web_url.as_deref().and_then(web_url) {
            return Some(url_host(&web));
        }
        if let Some(remote) = identity
            .locator
            .as_ref()
            .and_then(|locator| web_url(&locator.remote_url))
        {
            return Some(url_host(&remote));
        }
        let keyed = identity
            .canonical_key
            .as_deref()
            .and_then(|key| key.split('/').next())
            .map(js_trim)
            .filter(|host| !host.is_empty());
        Some(keyed.map_or_else(|| self.0.kind.clone(), str::to_lowercase))
    }
}

fn bitbucket_host() -> Bitbucket {
    let data = bitbucket::definition();
    Bitbucket(SourceControlDefinition {
        kind: data.kind,
        label: data.label,
        picker_label: data.picker_label,
        icon: json_icon(&bitbucket_icon::icon),
        search_keywords: None,
        credentials: None,
        change_request: pull_request_terminology(),
        repository_path_hint: data.repository_path_hint,
        public_host: Some(data.public_host),
        publish_description: data.publish_description,
    })
}

impl SourceControlHost for Bitbucket {
    fn definition(&self) -> &SourceControlDefinition {
        &self.0
    }

    fn parse_change_request_url(&self, url: &Url) -> Option<ParsedChangeRequestUrl> {
        bitbucket::is_bitbucket_host(&hostname(url))
            .then(|| change_request(url, &BITBUCKET_CHANGE_REQUEST))
            .flatten()
    }

    fn parse_commit_url(&self, url: &Url, _known: bool) -> Option<CommitLink> {
        bitbucket::is_bitbucket_host(&hostname(url))
            .then(|| commit(url, &BITBUCKET_COMMIT))
            .flatten()
    }

    fn repository_url_from_page(&self, url: &Url, _known: bool) -> Option<String> {
        bitbucket::is_bitbucket_host(&hostname(url))
            .then(|| page(url, &BITBUCKET_PAGE))
            .flatten()
    }

    fn canonical_repository_key(&self, key: &str) -> Option<String> {
        bitbucket::canonical_repository_key(key)
    }

    fn repository_key_from_remote(&self, key: &str) -> Option<String> {
        bitbucket::repository_key_from_remote(key)
    }

    fn recognize_remote(&self, remote: &GitRemoteHost) -> Option<SourceControlProviderInfo> {
        let name = remote.hostname.as_str();
        if name == "bitbucket.org" || name.ends_with(".bitbucket.org") {
            Some(provider(
                &self.0.kind,
                "Bitbucket",
                "https://bitbucket.org".to_owned(),
            ))
        } else if name.split('.').any(|label| label == "bitbucket") {
            Some(provider(
                &self.0.kind,
                "Bitbucket Self-Hosted",
                format!("https://{}", remote.host),
            ))
        } else {
            None
        }
    }
}

fn azure_host() -> AzureDevOps {
    let data = azure::definition();
    AzureDevOps(SourceControlDefinition {
        kind: data.kind,
        label: data.label,
        picker_label: data.picker_label,
        icon: json_icon(&azure_icon::icon),
        search_keywords: None,
        credentials: None,
        change_request: pull_request_terminology(),
        repository_path_hint: data.repository_path_hint,
        public_host: data.public_host,
        publish_description: data.publish_description,
    })
}

/// `String(identity.displayName).split("/")`.
fn display_segments(display_name: Option<&str>) -> std::str::Split<'_, char> {
    display_name.unwrap_or_default().split('/')
}

impl SourceControlHost for AzureDevOps {
    fn definition(&self) -> &SourceControlDefinition {
        &self.0
    }

    fn change_request_close_command(&self) -> Option<&'static Regex> {
        azure::CHANGE_REQUEST_CLOSE_COMMAND.as_ref()
    }

    fn parse_change_request_url(&self, url: &Url) -> Option<ParsedChangeRequestUrl> {
        let mut link = change_request(url, &AZURE_CHANGE_REQUEST)?;
        link.authority = url.port().map(|_| url_host(url));
        Some(link)
    }

    fn parse_commit_url(&self, url: &Url, _known: bool) -> Option<CommitLink> {
        commit(url, &AZURE_COMMIT)
    }

    fn parse_issue_url(&self, url: &Url, _known: bool) -> Option<IssueLink> {
        let legacy = hostname(url).ends_with(".visualstudio.com");
        let mut link = issue(url, &AZURE_WORK_ITEM).or_else(|| {
            legacy
                .then(|| issue(url, &AZURE_LEGACY_WORK_ITEM))
                .flatten()
        })?;
        let scope = link
            .scope
            .split('/')
            .map(azure::decode_url_path_segment)
            .collect::<Vec<_>>()
            .join("/")
            .to_lowercase();
        if legacy {
            link.scope_alias = DEFAULT_COLLECTION
                .as_ref()
                .and_then(|route| route.captures(&scope))
                .map(|found| found[1].to_owned())
                .or_else(|| (!scope.contains('/')).then(|| format!("defaultcollection/{scope}")));
        }
        link.scope = scope;
        Some(link)
    }

    fn repository_selector(&self, identity: &RepositorySelectorIdentity) -> Option<Option<String>> {
        let last = display_segments(identity.display_name.as_deref()).rfind(|part| *part != "_git");
        let name = identity
            .name
            .as_deref()
            .filter(|name| !name.is_empty())
            .or(last)
            .filter(|name| !name.is_empty());
        Some(name.map(azure::decode_url_path_segment))
    }

    fn issue_scope(&self, identity: &IssueScopeIdentity) -> Option<Option<String>> {
        let segments: Vec<String> = display_segments(identity.display_name.as_deref())
            .filter(|part| !part.is_empty())
            .map(azure::decode_url_path_segment)
            .collect();
        let at = segments.iter().position(|part| part == "_git");
        Some((|| {
            let at = at?;
            if at == 2 {
                return Some(segments[..at].join("/"));
            }
            if at > 1 {
                return None;
            }
            let repository = segments.get(at + 1)?;
            let host = identity
                .canonical_key
                .as_deref()
                .and_then(|key| key.split('/').next())
                .unwrap_or_default()
                .to_lowercase();
            let legacy = host.ends_with(".visualstudio.com");
            if at == 0 {
                return legacy.then(|| repository.clone());
            }
            let first = segments.first()?;
            if host == "dev.azure.com" {
                return Some(format!("{first}/{repository}"));
            }
            if !legacy {
                return None;
            }
            Some(if first.to_lowercase() == "defaultcollection" {
                repository.clone()
            } else {
                first.clone()
            })
        })())
    }

    fn canonical_repository_key(&self, key: &str) -> Option<String> {
        azure::canonical_repository_key(key)
    }

    fn repository_key_from_remote(&self, key: &str) -> Option<String> {
        azure::repository_key_from_remote(key)
    }

    fn recognize_remote(&self, remote: &GitRemoteHost) -> Option<SourceControlProviderInfo> {
        azure::is_azure_hostname(&remote.hostname).then(|| {
            provider(
                &self.0.kind,
                "Azure DevOps",
                format!("https://{}", remote.host),
            )
        })
    }
}

/// `builtInSourceControlDefinitions`.
///
/// GitHub comes first as the client default for unknown hosts. GitCafe, TanStack Source and Origin
/// claim URLs first: GitHub and Forgejo accept the same routes on any hostname. TanStack Source is
/// a private beta: every reader knows its URLs, and only a server with its flag on offers the
/// forge. The only error is a kind defined twice.
pub fn built_in_source_control_definitions() -> Result<SourceControlDefinitionRegistry, String> {
    let definitions: Vec<Arc<dyn SourceControlHost>> = vec![
        Arc::new(github_host()),
        Arc::new(cursor_host()),
        Arc::new(gitlab_host()),
        Arc::new(gitcafe_host()),
        Arc::new(tanstack_host()),
        Arc::new(forgejo_host()),
        Arc::new(bitbucket_host()),
        Arc::new(azure_host()),
    ];
    let kinds = |kinds: &[&str]| kinds.iter().map(|k| (*k).to_owned()).collect::<Vec<_>>();
    make_source_control_definition_registry(
        definitions,
        &kinds(&[
            "gitcafe",
            "tanstack-source",
            "cursor-origin",
            "azure-devops",
        ]),
        &kinds(&[
            "gitcafe",
            "tanstack-source",
            "cursor-origin",
            "forgejo",
            "github",
            "gitlab",
            "azure-devops",
            "bitbucket",
        ]),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::server_source_control_provider::{
        RepositoryIdentity, RepositoryIdentityLocator, RepositoryOrigin,
    };

    fn registry() -> SourceControlDefinitionRegistry {
        built_in_source_control_definitions().unwrap()
    }

    fn selector(display: &str, name: &str) -> RepositorySelectorIdentity {
        RepositorySelectorIdentity {
            provider: Some("azure-devops".to_owned()),
            display_name: Some(display.to_owned()),
            owner: Some("contoso".to_owned()),
            name: Some(name.to_owned()),
        }
    }

    #[test]
    fn close_commands_match_the_typescript_patterns() {
        let closes = |command: &str| -> Vec<String> {
            let registry = registry();
            let hosts = registry.definitions().iter();
            hosts
                .filter(|host| {
                    let close = host.change_request_close_command();
                    close.is_some_and(|close| close.is_match(command))
                })
                .map(|host| host.definition().kind.clone())
                .collect()
        };
        for (command, kind) in [
            ("gh pr merge 1", "github"),
            ("(gh\u{feff}pr\n close)", "github"),
            ("gh stack merge", "github"),
            ("origin pr close 1", "cursor-origin"),
            ("glab mr accept 1", "gitlab"),
            ("cafe stack close", "gitcafe"),
            ("src pr merge 1", "tanstack-source"),
            ("gt pr merge 1", "forgejo"),
            ("fj pr close 1", "forgejo"),
            (
                "az repos pr update --id 1 --status=\"completed\"",
                "azure-devops",
            ),
            (
                "az repos pr update --status 'abandoned' --id 1",
                "azure-devops",
            ),
        ] {
            assert_eq!(closes(command), [kind], "{command}");
        }
        for command in [
            "GH pr merge 1",
            "gh PR merge 1",
            "gh stack close",
            "gh pr merged",
            "rgh pr merge",
            "gh\u{85}pr merge",
            "gh pr 'merge' 1",
            "az repos pr update --id 1; echo --status completed",
            "az repos pr update --status completedness",
            "az repos pr update --status active",
        ] {
            assert_eq!(closes(command), [] as [&str; 0], "{command}");
        }
    }

    #[test]
    fn keeps_display_order_and_has_every_host_once() {
        let kinds: Vec<String> = registry()
            .definitions()
            .iter()
            .map(|d| d.definition().kind.clone())
            .collect();
        assert_eq!(
            kinds,
            [
                "github",
                "cursor-origin",
                "gitlab",
                "gitcafe",
                "tanstack-source",
                "forgejo",
                "bitbucket",
                "azure-devops"
            ]
        );
        assert!(
            registry()
                .definitions()
                .iter()
                .all(|d| d.definition().icon.is_some())
        );
        assert_eq!(registry().get(None).definition().kind, "github");
        assert_eq!(
            registry().get(Some("nope")).definition().label,
            "source control"
        );
        let twice: Vec<Arc<dyn SourceControlHost>> =
            vec![Arc::new(github_host()), Arc::new(github_host())];
        assert_eq!(
            make_source_control_definition_registry(twice, &[], &[]).err(),
            Some("Source control host 'github' is defined more than once.".to_owned())
        );
    }

    #[test]
    fn claims_host_specific_urls_before_the_any_host_routes() {
        let registry = registry();
        let kind = |url: &str| {
            registry
                .find_by_change_request_url(url)
                .map(|d| d.definition().kind.clone())
        };
        assert_eq!(
            kind("https://git.cafe/a/b/pull/1").as_deref(),
            Some("gitcafe")
        );
        assert_eq!(
            kind("https://ghe.example/a/b/pull/1").as_deref(),
            Some("github")
        );
        assert_eq!(
            kind("https://cursor.com/codebase/a/b/pull/1").as_deref(),
            Some("cursor-origin")
        );
        assert!(registry.is_same_change_request(
            "https://github.com/A/b/pull/1",
            "https://github.com/a/B/pull/1/files"
        ));
        assert_eq!(
            registry
                .recognize_remote("git@gitlab.example.com:a/b.git")
                .map(|info| info.name),
            Some("GitLab Self-Hosted".to_owned())
        );
        assert_eq!(
            registry
                .recognize_remote("https://git.example.com:8443/a/b.git")
                .map(|info| (info.kind, info.base_url)),
            Some((
                "unknown".to_owned(),
                "https://git.example.com:8443".to_owned()
            ))
        );
        assert_eq!(registry.recognize_remote("/tmp/repo"), None);
    }

    #[test]
    fn gives_a_repository_the_same_key_over_ssh_as_over_https() {
        let registry = registry();
        for remote in [
            "git@ssh.dev.azure.com:v3/T3Tools/Platform/T3Code",
            "ssh://git@ssh.dev.azure.com:22/v3/T3Tools/Platform/T3Code",
            "https://T3Tools@dev.azure.com/T3Tools/Platform/_git/T3Code",
        ] {
            assert_eq!(
                registry.repository_key_from_remote(remote),
                "dev.azure.com/t3tools/platform/_git/t3code",
                "{remote}"
            );
        }
        for remote in [
            "git@bitbucket.org:Workspace/Repo.git",
            "git@ssh.bitbucket.org:Workspace/Repo.git",
            "ssh://git@altssh.bitbucket.org:443/Workspace/Repo.git",
            "https://bitbucket.org/Workspace/Repo.git",
        ] {
            assert_eq!(
                registry.repository_key_from_remote(remote),
                "bitbucket.org/workspace/repo",
                "{remote}"
            );
        }
        for remote in [
            "git@ssh.dev.azure.com:v3/acme/platform/tool.git",
            "https://dev.azure.com/acme/platform/_git/tool.git",
        ] {
            assert_eq!(
                registry.repository_key_from_remote(remote),
                "dev.azure.com/acme/platform/_git/tool.git",
                "{remote}"
            );
        }
        assert_eq!(
            registry.repository_key_from_remote("git@github.com:acme/tool.git"),
            "github.com/acme/tool"
        );
        assert_eq!(
            registry.repository_key_from_remote("git@bitbucket.example.com:team/repo.git"),
            "bitbucket.example.com/team/repo"
        );
    }

    #[test]
    fn compares_every_spelling_on_dev_azure_com() {
        let registry = registry();
        for key in [
            "ssh.dev.azure.com/v3/org/project/repo",
            "vs-ssh.visualstudio.com/v3/org/project/repo",
            "org.visualstudio.com/project/_git/repo",
            "org.visualstudio.com/defaultcollection/project/_git/repo",
            "dev.azure.com/org/project/_git/repo",
        ] {
            assert_eq!(
                registry.canonical_repository_key(key),
                "dev.azure.com/org/project/_git/repo",
                "{key}"
            );
            assert_eq!(
                registry
                    .find_by_repository_key(key)
                    .map(|d| d.definition().kind.clone())
                    .as_deref(),
                Some("azure-devops")
            );
        }
        assert_eq!(
            registry.canonical_repository_key("tfs.example/c/p/_git/r"),
            "tfs.example/c/p/_git/r"
        );
        assert!(
            registry
                .find_by_repository_key("tfs.example/c/p/_git/r")
                .is_none()
        );
    }

    #[test]
    fn names_an_azure_repository_by_its_own_decoded_name() {
        let registry = registry();
        assert_eq!(
            registry.repository_selector(Some(&selector(
                "contoso/payments/_git/checkout",
                "checkout"
            ))),
            Some("checkout".to_owned())
        );
        assert_eq!(
            registry.repository_selector(Some(&selector(
                "contoso/payments%20(eu)/_git/checkout%20(eu)",
                "checkout%20(eu)"
            ))),
            Some("checkout (eu)".to_owned())
        );
    }

    #[test]
    fn binds_the_fork_named_by_origin_on_the_same_host() {
        let identity = RepositoryIdentity {
            canonical_key: "github.com/acme/web".to_owned(),
            locator: RepositoryIdentityLocator {
                source: "git-remote".to_owned(),
                remote_name: "upstream".to_owned(),
                remote_url: "git@github.com:acme/web.git".to_owned(),
            },
            display_name: Some("acme/web".to_owned()),
            provider: Some("github".to_owned()),
            origin: Some(RepositoryOrigin {
                canonical_key: "github.com/me/web".to_owned(),
                remote_url: Some("git@github.com:me/web.git".to_owned()),
                display_name: None,
            }),
            ..RepositoryIdentity::default()
        };
        let scopes: Vec<String> = registry()
            .issue_bindings(Some(&identity))
            .into_iter()
            .map(|binding| binding.scope)
            .collect();
        assert_eq!(scopes, ["acme/web", "me/web"]);
    }

    #[test]
    fn reads_credentialed_github_media() {
        let registry = registry();
        let media = |url: &str| registry.media_url(url).map(|found| found.media);
        let file = media("https://github.com/a/b/blob/main/x%20y.png").unwrap();
        assert_eq!(
            file.fetch_url,
            "https://raw.githubusercontent.com/a/b/main/x%20y.png"
        );
        assert_eq!(file.file_name, "x y.png");
        assert_eq!(file.immutable, None);
        let upload = media("https://github.com/user-attachments/assets/ab-1").unwrap();
        assert_eq!(upload.kind.as_deref(), Some("video"));
        assert!(media("https://objects.githubusercontent.com/x").is_none());
        assert!(media("http://github.com/user-attachments/assets/ab-1").is_none());
    }

    #[test]
    fn keeps_a_recognized_hosts_page_routes_to_itself() {
        let registry = registry();
        assert_eq!(
            registry.repository_url_from_page("https://github.com/a/b/tree/main/src"),
            Some("https://github.com/a/b".to_owned())
        );
        assert_eq!(
            registry.repository_url_from_page("https://host.example/a/b.git"),
            None
        );
        assert_eq!(
            canonicalize_git_cafe_pull_request_url("https://git.cafe/A/b/pull/3/files"),
            "https://git.cafe/a/b/pulls/3"
        );
    }
}
