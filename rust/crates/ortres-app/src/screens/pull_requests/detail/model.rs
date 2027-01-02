//! A pull request as the server sends it, and the rules the page follows.
//! Field names are those of `packages/contracts/src/pullRequest.ts`.

use ortres_client::pull_request_checks::{PullRequestCheck, PullRequestCheckStatus};
use ortres_client::pull_request_editing::{
    EditingSubject, MaintainerEditsSubject, PullRequestCommentKind, PullRequestEditCapabilities,
    PullRequestViewerPermissions, can_edit_pull_request_change_request,
    can_edit_pull_request_comment, can_edit_pull_request_maintainer_edits,
};
use ortres_shared::date_parse::date_parse;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use super::strings as copy;
use crate::data::DataError;
use crate::shell::route::Route;
use ortres_client::connection::RpcError;

/// Which pull request, as every `pullRequests.*` call names it.
#[derive(Clone, Debug, PartialEq)]
pub struct Reference {
    pub project_id: String,
    pub host: Option<String>,
    pub repository: String,
    pub number: u64,
}

impl Reference {
    pub fn payload(&self) -> Value {
        self.with(json!({}))
    }

    pub fn with(&self, extra: Value) -> Value {
        let mut payload = json!({
            "projectId": self.project_id,
            "repository": self.repository,
            "number": self.number,
        });
        if let Some(host) = &self.host {
            payload["host"] = json!(host);
        }
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                payload[key] = value;
            }
        }
        payload
    }

    /// The address of its page in the app.
    pub fn route(&self) -> String {
        let Some(mut url) = ortres_shared::url::parse_url("http://localhost/pull-requests", None)
        else {
            return "/pull-requests".to_owned();
        };
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("repository", &self.repository)
                .append_pair("number", &self.number.to_string())
                .append_pair("selectedProjectId", &self.project_id);
            if let Some(host) = &self.host {
                query.append_pair("selectedHost", host);
            }
        }
        format!("{}?{}", url.path(), url.query().unwrap_or_default())
    }
}

/// What the address of the page names, before a project is found for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub project_id: Option<String>,
    pub host: Option<String>,
    pub repository: String,
    pub number: u64,
    pub url: Option<String>,
}

impl Target {
    pub fn from_route(route: &Route) -> Option<Self> {
        let query = query_pairs(route.search());
        let find = |key: &str| {
            query
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.trim_matches('"').to_owned())
                .filter(|value| !value.is_empty())
        };
        let url = find("selectedUrl").filter(|url| url.len() <= 4096);
        let linked = url.as_deref().and_then(parse_change_request_url);
        let named = find("repository").zip(find("number").and_then(|number| number.parse().ok()));
        let (host, repository, number) = match (named, linked) {
            (Some((repository, number)), linked) => {
                let host = find("selectedHost").or(linked.map(|(host, _, _)| host));
                (host, repository, number)
            }
            (None, Some((host, repository, number))) => (Some(host), repository, number),
            (None, None) => return None,
        };
        Some(Self {
            project_id: find("selectedProjectId"),
            host,
            repository,
            number,
            url,
        })
    }

    /// The first project of `projects` that is a checkout of this repository, unless the address
    /// already names one.
    pub fn resolve<'a>(&self, projects: impl Iterator<Item = &'a Value>) -> Option<Reference> {
        let project_id = match &self.project_id {
            Some(id) => id.clone(),
            None => projects
                .filter(|project| self.matches_project(project))
                .find_map(|project| project.get("id")?.as_str().map(str::to_owned))?,
        };
        Some(Reference {
            project_id,
            host: self.host.clone(),
            repository: self.repository.clone(),
            number: self.number,
        })
    }

    fn matches_project(&self, project: &Value) -> bool {
        let Some(key) = project
            .pointer("/repositoryIdentity/canonicalKey")
            .and_then(Value::as_str)
        else {
            return false;
        };
        let Some((host, path)) = key.split_once('/') else {
            return false;
        };
        path.eq_ignore_ascii_case(&self.repository)
            && self
                .host
                .as_deref()
                .is_none_or(|wanted| wanted.eq_ignore_ascii_case(host))
    }
}

pub fn query_pairs(search: &str) -> Vec<(String, String)> {
    ortres_shared::url::parse_url(&format!("http://localhost/?{search}"), None)
        .map(|url| {
            url.query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect()
        })
        .unwrap_or_default()
}

/// Host, repository and number of a pull request's page on any host the web app knows.
pub fn parse_change_request_url(url: &str) -> Option<(String, String, u64)> {
    let url = ortres_shared::url::parse_url(url, None)?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let mut host = url.host_str()?.to_lowercase();
    let mut segments: Vec<&str> = url.path().split('/').filter(|it| !it.is_empty()).collect();
    if matches!(host.as_str(), "cursor.com" | "www.cursor.com") {
        if segments.first() != Some(&"codebase") {
            return None;
        }
        segments.remove(0);
        host = "origin.cursor.com".to_owned();
    }
    let route = segments.iter().position(|segment| {
        matches!(
            *segment,
            "pull" | "pulls" | "merge_requests" | "pull-requests" | "pullrequest"
        )
    })?;
    let number = segments.get(route + 1)?.parse().ok().filter(|it| *it > 0)?;
    let mut repository = &segments[..route];
    if repository.last() == Some(&"-") {
        repository = &repository[..repository.len() - 1];
    }
    (repository.len() >= 2).then(|| (host, repository.join("/"), number))
}

/// The page of the repository a pull request's own address belongs to.
pub fn repository_url(url: &str) -> Option<String> {
    [
        "/pull/",
        "/pulls/",
        "/-/merge_requests/",
        "/pull-requests/",
        "/pullrequest/",
    ]
    .iter()
    .find_map(|route| url.rfind(route))
    .map(|end| url[..end].to_owned())
}

/// The host's own word for a pull request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Term {
    #[default]
    PullRequest,
    MergeRequest,
}

impl Term {
    pub fn of(provider: &str) -> Self {
        if provider == "gitlab" {
            Self::MergeRequest
        } else {
            Self::PullRequest
        }
    }

    pub fn lower(self) -> &'static str {
        match self {
            Self::PullRequest => copy::PULL_REQUEST,
            Self::MergeRequest => copy::MERGE_REQUEST,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::PullRequest => copy::PULL_REQUEST_TITLE,
            Self::MergeRequest => copy::MERGE_REQUEST_TITLE,
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Self::PullRequest => copy::PR,
            Self::MergeRequest => copy::MR,
        }
    }
}

pub fn host_label(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "github" => "GitHub",
        "gitlab" => "GitLab",
        "forgejo" => "Forgejo",
        "gitcafe" => "GitCafe",
        "bitbucket" => "Bitbucket",
        "azure-devops" => "Azure DevOps",
        "cursor-origin" => "Cursor Origin",
        _ => return None,
    })
}

/// The address of a person's page on the host, where the host has one that can be built.
pub fn author_profile_url(provider: &str, login: &str, url: &str) -> Option<String> {
    let known = provider == "gitlab" || (provider == "github" && !login.ends_with("[bot]"));
    let plain = !login.is_empty()
        && login
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let url = ortres_shared::url::parse_url(url, None)?;
    (known && plain).then(|| format!("{}/{login}", url.origin().ascii_serialization()))
}

/// Null where the contract allows it reads as the default, like a field left out.
fn or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

pub fn parse_check(value: &Value) -> Option<PullRequestCheck> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(PullRequestCheck {
        name: text("name")?,
        status: match value.get("status")?.as_str()? {
            "pending" => PullRequestCheckStatus::Pending,
            "action-required" => PullRequestCheckStatus::ActionRequired,
            "success" => PullRequestCheckStatus::Success,
            "failure" => PullRequestCheckStatus::Failure,
            "skipped" => PullRequestCheckStatus::Skipped,
            "cancelled" => PullRequestCheckStatus::Cancelled,
            _ => PullRequestCheckStatus::Neutral,
        },
        description: text("description"),
        url: text("url"),
        required: value.get("required").and_then(Value::as_bool),
        placeholder: value.get("placeholder").and_then(Value::as_bool),
    })
}

fn checks<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<PullRequestCheck>, D::Error> {
    let values = Vec::<Value>::deserialize(deserializer)?;
    Ok(values.iter().filter_map(parse_check).collect())
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Actor {
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

impl Actor {
    /// The name with the login behind it, or the login alone.
    pub fn full_name(&self) -> String {
        match &self.name {
            Some(name) if !name.is_empty() && *name != self.login => {
                format!("{name} (@{})", self.login)
            }
            _ => self.login.clone(),
        }
    }
}

pub fn login_of(actor: Option<&Actor>) -> &str {
    actor.map_or("ghost", |actor| actor.login.as_str())
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Label {
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewCapabilities {
    pub inline_comment: bool,
    pub range_comment: bool,
    pub reply: bool,
    pub resolve: bool,
    pub verdicts: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ReviewerCapabilities {
    pub request: bool,
    pub list_candidates: bool,
    pub search_candidates: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct EditCapabilities {
    pub change_request: bool,
    pub comment: bool,
    pub maintainer_edits: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Capabilities {
    pub diff: bool,
    pub comment: bool,
    pub actions: Vec<String>,
    pub merge_methods: Vec<String>,
    pub delete_branch: bool,
    pub update_methods: Vec<String>,
    pub reactions: bool,
    pub review: ReviewCapabilities,
    pub reviewers: ReviewerCapabilities,
    pub edit: Option<EditCapabilities>,
    pub stacks: bool,
    pub stack_actions: bool,
    pub stack_auto_merge: bool,
    pub labels: bool,
    /// Who keeps the ticks of read files: the `host` or this `environment`.
    pub viewed_files: Option<String>,
    pub mentions: bool,
    pub reference_sigils: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ViewerPermissions {
    pub stack_rebase: bool,
    pub actions: Vec<String>,
    pub comment: bool,
    pub resolve: bool,
    pub verdicts: Vec<String>,
    pub request_reviewers: bool,
    pub update_methods: Vec<String>,
    pub labels: Option<bool>,
    pub edit_change_request: Option<bool>,
    pub maintainer_edits: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Detail {
    pub provider: String,
    pub capabilities: Capabilities,
    pub viewer_permissions: ViewerPermissions,
    pub project_id: String,
    pub workspace_root: String,
    pub repository: String,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub url: String,
    pub author: Option<Actor>,
    pub state: String,
    pub is_draft: bool,
    pub mergeability: String,
    pub additions: u64,
    pub deletions: u64,
    pub changed_files: u64,
    pub head_branch: String,
    pub head_repository_name_with_owner: Option<String>,
    pub head_sha: Option<String>,
    pub base_branch: String,
    pub created_at: String,
    pub updated_at: String,
    pub observed_at: Option<f64>,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    pub reviewers: Vec<Actor>,
    pub labels: Vec<Label>,
    #[serde(deserialize_with = "checks")]
    pub checks: Vec<PullRequestCheck>,
    pub merge_capabilities: std::collections::HashMap<String, bool>,
    pub viewer: Option<String>,
    pub base_comparison: Option<String>,
    pub behind_by: Option<u64>,
    pub auto_merge_enabled: Option<bool>,
    pub auto_merge_method: Option<String>,
    pub unresolved_threads_block_merge: Option<bool>,
    #[serde(deserialize_with = "or_default")]
    pub workflow_approvals_required: u64,
    pub maintainer_can_modify: Option<bool>,
    pub visibility: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Reaction {
    pub content: String,
    pub count: u64,
    pub actors: Vec<String>,
    pub viewer_has_reacted: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Comment {
    pub id: String,
    pub kind: String,
    pub author: Option<Actor>,
    pub body: String,
    pub created_at: String,
    pub url: Option<String>,
    pub path: Option<String>,
    pub review_state: Option<String>,
    pub reactions: Vec<Reaction>,
    pub can_edit: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Thread {
    pub id: String,
    pub path: Option<String>,
    pub line: Option<u64>,
    pub side: Option<String>,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<Comment>,
    pub comment_count: Option<usize>,
    pub next_comments_cursor: Option<String>,
    pub can_resolve: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Commit {
    pub oid: String,
    pub message_headline: String,
    pub committed_date: String,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub authors: Vec<Actor>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Activity {
    pub author: Option<Actor>,
    pub reviewers: Option<Vec<Actor>>,
    pub comments: Vec<Comment>,
    pub comment_count: usize,
    pub comments_truncated: bool,
    pub review_threads: Vec<Thread>,
    pub overview_threads: Vec<Thread>,
    pub commits: Vec<Commit>,
    pub reactions: Vec<Reaction>,
}

impl Activity {
    /// The host's count, or what was loaded where that is more.
    pub fn total_comments(&self) -> usize {
        let mut ids: Vec<&str> = self
            .comments
            .iter()
            .chain(self.review_threads.iter().flat_map(|it| &it.comments))
            .map(|comment| comment.id.as_str())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        self.comment_count.max(ids.len())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChecksState {
    Passing,
    Failing,
    Pending,
}

pub fn checks_state(checks: &[PullRequestCheck]) -> Option<ChecksState> {
    use PullRequestCheckStatus as Status;
    let has = |wanted: &[Status]| checks.iter().any(|check| wanted.contains(&check.status));
    if has(&[Status::Failure, Status::Cancelled]) {
        Some(ChecksState::Failing)
    } else if has(&[Status::Pending, Status::ActionRequired]) {
        Some(ChecksState::Pending)
    } else {
        has(&[Status::Success]).then_some(ChecksState::Passing)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primary {
    Resolve,
    Ready,
    Merge,
    EnableAutoMerge,
    AutoMergeArmed,
    Merged,
    Closed,
}

/// How far the branch is behind its base, and the ways the viewer may catch it up.
#[derive(Clone, Debug, PartialEq)]
pub struct Freshness {
    pub behind_by: Option<u64>,
    pub methods: Vec<String>,
}

impl Detail {
    pub fn term(&self) -> Term {
        Term::of(&self.provider)
    }

    pub fn is_open(&self) -> bool {
        self.state == "open"
    }

    /// Someone who may only read sees the page without its controls.
    pub fn read_only(mut self) -> Self {
        self.capabilities.reactions = false;
        self.capabilities.edit = Some(EditCapabilities::default());
        self.viewer_permissions = ViewerPermissions {
            labels: Some(false),
            ..ViewerPermissions::default()
        };
        self
    }

    /// Whether the host has the action and the viewer may use it.
    pub fn can(&self, action: &str) -> bool {
        let has = |list: &[String]| list.iter().any(|it| it == action);
        has(&self.capabilities.actions) && has(&self.viewer_permissions.actions)
    }

    pub fn conflicting(&self) -> bool {
        self.is_open() && self.mergeability == "conflicting"
    }

    pub fn merge_methods(&self) -> Vec<&str> {
        self.capabilities
            .merge_methods
            .iter()
            .filter(|method| self.merge_capabilities.get(*method) == Some(&true))
            .map(String::as_str)
            .collect()
    }

    pub fn can_delete_branch(&self) -> bool {
        !self.is_open() && self.capabilities.delete_branch && self.can("delete-branch")
    }

    pub fn verdicts(&self) -> Vec<&str> {
        self.capabilities
            .review
            .verdicts
            .iter()
            .filter(|verdict| self.viewer_permissions.verdicts.contains(verdict))
            .map(String::as_str)
            .collect()
    }

    pub fn can_comment(&self) -> bool {
        self.capabilities.comment && self.viewer_permissions.comment
    }

    pub fn freshness(&self) -> Option<Freshness> {
        (self.is_open()
            && self.base_comparison.as_deref() == Some("behind")
            && self.mergeability == "mergeable")
            .then(|| Freshness {
                behind_by: self.behind_by,
                methods: self
                    .capabilities
                    .update_methods
                    .iter()
                    .filter(|method| self.viewer_permissions.update_methods.contains(method))
                    .cloned()
                    .collect(),
            })
    }

    /// `can_merge` is false while a stack owns the merge.
    pub fn primary(&self, checks: Option<ChecksState>, can_merge: bool) -> Option<Primary> {
        match self.state.as_str() {
            "merged" => return Some(Primary::Merged),
            "closed" => return Some(Primary::Closed),
            _ => {}
        }
        if self.conflicting() {
            return Some(Primary::Resolve);
        }
        if self.is_draft {
            return self.can("ready").then_some(Primary::Ready);
        }
        if self.auto_merge_enabled == Some(true) {
            return Some(Primary::AutoMergeArmed);
        }
        if self.mergeability == "waiting-for-approval" {
            return None;
        }
        if self.merge_methods().is_empty() {
            return None;
        }
        if self.auto_merge_enabled == Some(false)
            && checks.is_some_and(|state| state != ChecksState::Passing)
            && can_merge
            && self.can("enable-auto-merge")
        {
            return Some(Primary::EnableAutoMerge);
        }
        (can_merge && self.can("merge")).then_some(Primary::Merge)
    }

    pub fn checkout_command(&self) -> Option<String> {
        let number = self.number;
        Some(match self.provider.as_str() {
            "gitlab" => format!("glab mr checkout {number}"),
            "gitcafe" => format!("cafe pr checkout {number}"),
            "azure-devops" => format!("az repos pr checkout --id {number}"),
            "cursor-origin" => format!("origin pr checkout {number}"),
            "forgejo" => {
                let repository = repository_url(&self.url)?.replace('\'', "'\\''");
                format!(
                    "git fetch '{repository}' refs/pull/{number}/head && git checkout -B pulls/{number} FETCH_HEAD"
                )
            }
            "bitbucket" => {
                let head = self.head_repository_name_with_owner.as_deref()?;
                let safe = |text: &str| {
                    !text.starts_with('-')
                        && text.chars().all(|c| {
                            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/')
                        })
                };
                if !safe(head) || !safe(&self.head_branch) {
                    return None;
                }
                format!(
                    "git clone --single-branch --branch {} https://bitbucket.org/{head}.git t3code-pr-{number}",
                    self.head_branch
                )
            }
            _ => format!("gh pr checkout {number}"),
        })
    }

    fn edit_capabilities(&self) -> Option<PullRequestEditCapabilities> {
        self.capabilities
            .edit
            .as_ref()
            .map(|edit| PullRequestEditCapabilities {
                change_request: edit.change_request,
                comment: edit.comment,
                maintainer_edits: edit.maintainer_edits,
            })
    }

    fn editing_permissions(&self) -> PullRequestViewerPermissions {
        PullRequestViewerPermissions {
            actions: self.viewer_permissions.actions.clone(),
            resolve: self.viewer_permissions.resolve,
            edit_change_request: self.viewer_permissions.edit_change_request,
            maintainer_edits: self.viewer_permissions.maintainer_edits,
        }
    }

    fn editing_subject(&self) -> EditingSubject {
        EditingSubject {
            author_login: self.author.as_ref().map(|author| author.login.clone()),
            edit: self.edit_capabilities(),
            viewer: self.viewer.clone(),
            viewer_permissions: self.editing_permissions(),
        }
    }

    /// The title and the description.
    pub fn can_edit(&self) -> bool {
        can_edit_pull_request_change_request(&self.editing_subject())
    }

    pub fn can_edit_comment(&self, comment: &Comment) -> bool {
        let kind = match comment.kind.as_str() {
            "review" => PullRequestCommentKind::Review,
            "review-comment" => PullRequestCommentKind::ReviewComment,
            _ => PullRequestCommentKind::IssueComment,
        };
        can_edit_pull_request_comment(
            &self.editing_subject(),
            kind,
            comment.author.as_ref().map(|author| author.login.as_str()),
            comment.can_edit,
        )
    }

    pub fn can_edit_maintainer_edits(&self) -> bool {
        can_edit_pull_request_maintainer_edits(&MaintainerEditsSubject {
            open: self.is_open(),
            edit: self.edit_capabilities(),
            viewer_permissions: self.editing_permissions(),
            maintainer_can_modify: self.maintainer_can_modify,
        })
    }

    /// GitCafe has no reactions on a review itself.
    pub fn can_react(&self, comment: &Comment) -> bool {
        self.capabilities.reactions && !(self.provider == "gitcafe" && comment.kind == "review")
    }
}

/// The first method of these that the repository allows.
pub fn resolve_merge_method(
    allowed: &[&str],
    current: Option<&str>,
    project_default: Option<&str>,
    last_selected: Option<&str>,
) -> String {
    [current, project_default, last_selected]
        .into_iter()
        .flatten()
        .find(|method| allowed.contains(method))
        .or_else(|| allowed.first().copied())
        .unwrap_or("merge")
        .to_owned()
}

/// A merge applies to the commits on screen, not to ones pushed since.
pub fn merge_head_pin(action: &str, head: Option<&str>) -> Value {
    match head {
        Some(head) if matches!(action, "merge" | "enable-auto-merge") => {
            json!({ "expectedHeadSha": head })
        }
        _ => json!({}),
    }
}

/// The base is not the repository's default branch, as `vcs.listRefs` names it.
pub fn is_stacked_base(base: &str, refs: &[Value]) -> bool {
    let flag = |entry: &Value, key: &str| entry.get(key).and_then(Value::as_bool) == Some(true);
    let Some(default) = refs.iter().find(|entry| flag(entry, "isDefault")) else {
        return false;
    };
    let name = default.get("name").and_then(Value::as_str).unwrap_or("");
    if !flag(default, "isRemote") {
        return name != base;
    }
    let remote = default
        .get("remoteName")
        .and_then(Value::as_str)
        .unwrap_or_else(|| name.split('/').next().unwrap_or(""));
    name.strip_prefix(&format!("{remote}/")).unwrap_or(name) != base
}

const FAILURE_MAX_LENGTH: usize = 320;

/// What the host said, or `hint` where it said nothing a reader can use.
pub fn readable_failure(error: &DataError, hint: &str) -> String {
    let raw = match error {
        DataError::Rpc { error, .. } => error.message().unwrap_or_default().to_owned(),
        other => other.to_string(),
    };
    readable_message(&raw, hint)
}

pub fn readable_message(raw: &str, hint: &str) -> String {
    const PREFIX: &str = "pull request operation ";
    let mut detail = raw.trim();
    if detail
        .get(..PREFIX.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(PREFIX))
        && let Some((operation, rest)) = detail[PREFIX.len()..].split_once(" failed:")
        && !operation.contains(char::is_whitespace)
    {
        detail = rest.trim();
    }
    if detail.is_empty() || is_tool_noise(detail) {
        return hint.to_owned();
    }
    if detail.chars().count() <= FAILURE_MAX_LENGTH {
        return detail.to_owned();
    }
    let kept: String = detail.chars().take(FAILURE_MAX_LENGTH - 1).collect();
    format!("{kept}…")
}

fn is_tool_noise(detail: &str) -> bool {
    let detail = detail.trim_end_matches('.').to_lowercase();
    if detail == "unknown error" {
        return true;
    }
    if let Some(code) = detail
        .strip_prefix("exited with ")
        .or_else(|| detail.strip_prefix("exit with "))
        .and_then(|rest| {
            rest.strip_prefix("code ")
                .or_else(|| rest.strip_prefix("status "))
        })
    {
        return code.chars().all(|c| c.is_ascii_digit());
    }
    let Some(tool) = detail.strip_suffix("failed") else {
        return false;
    };
    let mut rest = tool.trim();
    rest = rest.strip_suffix("command").unwrap_or(rest).trim();
    rest = rest
        .strip_suffix("cli")
        .or_else(|| rest.strip_suffix("api"))
        .unwrap_or(rest)
        .trim();
    rest.is_empty()
        || [
            "github",
            "gitlab",
            "forgejo",
            "gitcafe",
            "bitbucket",
            "azure devops",
            "cursor origin",
        ]
        .contains(&rest)
}

/// The host has no pull request with this number.
pub fn is_not_found(error: &DataError) -> bool {
    matches!(
        error,
        DataError::Rpc { error: RpcError::Fail(failure), .. }
            if failure.get("reason").and_then(Value::as_str) == Some("not-found")
    )
}

/// `just now`, `5m ago`, `3h ago`, `2d ago`.
pub fn relative_time(timestamp: &str, now_ms: i64) -> String {
    let Some(then) = date_parse(timestamp) else {
        return String::new();
    };
    let minutes = (now_ms - then).max(0) / 60_000;
    match minutes {
        0 => copy::JUST_NOW.to_owned(),
        1..60 => format!("{minutes}m ago"),
        60..1440 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    }
}

/// `1,234`
pub fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// `1 file`, `2 files`
pub fn counted(number: u64, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        grouped(number),
        if number == 1 { one } else { many }
    )
}

pub fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}
