#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/pullRequest/PullRequestService.ts`, part 3: ranking filter options,
//! and which of the server's projects sit on which host.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, LazyLock, Mutex};

use futures::future::{BoxFuture, FutureExt, Shared};
use futures::stream::{self, StreamExt};
use icu_collator::options::{CollatorOptions, Strength};
use icu_collator::{Collator, CollatorBorrowed};
use icu_locale_core::locale;
use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde_json::{Value, json};

use super::caller_context::{caller, with_caller};
use super::effect_cache::{Read, lock};
use super::provider_api::PullRequestProviderApi;
use super::pull_request_merge_event::{PullRequestService, REPOSITORY_CONCURRENCY};
use super::verdict_labels::{
    HostApi, SupportedProject, WorkspaceProjects, flag, list_cursor_key, operation_error_caused_by,
    text,
};
use crate::forge::source_control_core::shared_definition::{
    ChangeRequestHostIdentity, ChangeRequestHostLocator, RepositorySelectorIdentity,
};
use crate::forge::source_control_github::server_git_hub_repository_resolution::is_ssh_remote_url;
use crate::server_source_control_provider::{
    RepositoryIdentity, SourceControlProviderContext, SourceControlProviderError,
    SourceControlProviderInfo,
};

pub const FILTER_OPTIONS_LIMIT: usize = 100;

/// `localeCompare(…, { sensitivity: "base" })`: case and accents do not tell names apart.
static BASE_COLLATOR: LazyLock<Option<CollatorBorrowed<'static>>> = LazyLock::new(|| {
    let mut options = CollatorOptions::default();
    options.strength = Some(Strength::Primary);
    Collator::try_new(locale!("en-US").into(), options).ok()
});

fn base_compare(left: &str, right: &str) -> Ordering {
    match BASE_COLLATOR.as_ref() {
        Some(collator) => collator.compare(left, right),
        None => left.to_lowercase().cmp(&right.to_lowercase()),
    }
}

/// `rankFilterOptions`: exact matches first, then names that begin with the query, then the rest,
/// so a short query still puts the obvious answer at the top of a long list. With `host_order`,
/// ties keep the hosts' order instead of sorting by key.
pub fn rank_filter_options(
    pages: &[Value],
    query: Option<&str>,
    key_of: impl Fn(&Value) -> String,
    texts_of: impl Fn(&Value) -> Vec<Option<String>>,
    host_order: bool,
) -> (Vec<Value>, bool) {
    let query = js_trim(query.unwrap_or_default()).to_lowercase();
    let mut unique: IndexMap<String, &Value> = IndexMap::new();
    for item in pages
        .iter()
        .filter_map(|page| page["items"].as_array())
        .flatten()
    {
        unique.entry(key_of(item).to_lowercase()).or_insert(item);
    }
    let rank = |item: &Value| {
        let texts: Vec<String> = texts_of(item)
            .into_iter()
            .flatten()
            .filter(|text| !text.is_empty())
            .map(|text| text.to_lowercase())
            .collect();
        if query.is_empty() || texts.contains(&query) {
            Some(0)
        } else if texts.iter().any(|text| text.starts_with(&query)) {
            Some(1)
        } else if texts.iter().any(|text| text.contains(&query)) {
            Some(2)
        } else {
            None
        }
    };
    let mut ranked: Vec<(i32, String, &Value)> = unique
        .values()
        .filter_map(|item| Some((rank(item)?, key_of(item), *item)))
        .collect();
    ranked.sort_by(|left, right| {
        left.0.cmp(&right.0).then_with(|| {
            if host_order {
                Ordering::Equal
            } else {
                base_compare(&left.1, &right.1)
            }
        })
    });
    let truncated =
        ranked.len() > FILTER_OPTIONS_LIMIT || pages.iter().any(|page| flag(page, "truncated"));
    let items = ranked
        .into_iter()
        .take(FILTER_OPTIONS_LIMIT)
        .map(|(_, _, item)| item.clone())
        .collect();
    (items, truncated)
}

/// `remoteHostKey`.
pub fn remote_host_key(recognized: &SourceControlProviderInfo, remote_url: &str) -> String {
    let transport = if is_ssh_remote_url(remote_url) {
        "ssh"
    } else {
        "web"
    };
    format!("{}\n{transport}", recognized.base_url)
}

/// `httpRemoteHost`: an HTTP remote names its server's web host, port included.
pub fn http_remote_host(remote_url: &str) -> Option<String> {
    let remote = reqwest::Url::parse(remote_url).ok()?;
    if !matches!(remote.scheme(), "http" | "https") {
        return None;
    }
    let host = remote.host_str()?.to_lowercase();
    Some(match remote.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    })
}

static GIT_SUFFIX: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\.git/?$").ok());

/// `normalizeRepositoryName`.
pub fn normalize_repository_name(repository: &str) -> String {
    let lowered = js_trim(repository).to_lowercase();
    let name = match GIT_SUFFIX.as_ref() {
        Some(suffix) => suffix.replace(&lowered, "").into_owned(),
        None => lowered,
    };
    let segments: Vec<&str> = name
        .split(['/', ':'])
        .filter(|segment| !segment.is_empty())
        .collect();
    segments[segments.len().saturating_sub(2)..].join("/")
}

/// `isRepositoryAuthorized`.
pub fn is_repository_authorized(authorized: Option<&Value>, repository: &str) -> bool {
    let target = normalize_repository_name(repository);
    authorized.and_then(Value::as_array).is_some_and(|entries| {
        entries
            .iter()
            .filter_map(Value::as_str)
            .any(|entry| normalize_repository_name(entry) == target)
    })
}

/// `githubAppSignInHosts`: hosts where the GitHub App sign-in is active, so repository access is
/// explicit.
pub fn github_app_sign_in_hosts(settings: &serde_json::Map<String, Value>) -> HashSet<String> {
    settings
        .get("sourceControlHosts")
        .and_then(|hosts| hosts.get("github"))
        .and_then(|github| github.get("signIns"))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, session)| {
            session
                .as_str()
                .is_some_and(|session| !js_trim(session).is_empty())
        })
        .map(|(host, _)| host.clone())
        .collect()
}

/// `isHeadSha`: whether `expected` names `head`, as the full SHA or a hex prefix of at least 7
/// characters.
pub fn is_head_sha(head: &str, expected: &str) -> bool {
    let wanted = expected.to_lowercase();
    let prefix = wanted.len() >= 7
        && wanted
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if prefix {
        head.to_lowercase().starts_with(&wanted)
    } else {
        head == expected
    }
}

pub type ResolveContext = Arc<
    dyn Fn(
            &str,
            &SourceControlProviderContext,
        ) -> BoxFuture<
            'static,
            Result<Option<SourceControlProviderContext>, SourceControlProviderError>,
        > + Send
        + Sync,
>;

/// The parts of `SourceControlProviderRegistry` the service reads.
pub trait SourceControlProviders: Send + Sync {
    /// Whether the provider `get(kind)` answers defines `resolveRemoteWebHost`; false when `get`
    /// fails.
    fn resolves_remote_web_host(&self, kind: &str) -> BoxFuture<'static, bool>;
    /// `get(kind)`, then its `resolveRemoteWebHost`; none for a provider without one.
    fn resolve_remote_web_host(
        &self,
        kind: &str,
        cwd: &str,
        context: SourceControlProviderContext,
        resolve_context: ResolveContext,
    ) -> BoxFuture<'static, Result<Option<String>, SourceControlProviderError>>;
    /// `resolveHandle`, for the context of the handle it answers.
    fn resolve_handle(
        &self,
        cwd: &str,
        context: &SourceControlProviderContext,
    ) -> BoxFuture<'static, Result<Option<SourceControlProviderContext>, SourceControlProviderError>>;
}

/// `Pick<PullRequestListInput, "projectId" | "projectIds" | "host">`.
#[derive(Debug, Clone, Default)]
pub struct ProjectFilter {
    pub project_id: Option<String>,
    pub project_ids: Option<Vec<String>>,
    pub host: Option<String>,
}

impl ProjectFilter {
    pub fn project(project_id: &str) -> Self {
        Self {
            project_id: Some(project_id.to_owned()),
            ..Self::default()
        }
    }

    pub fn host(host: &str) -> Self {
        Self {
            host: Some(host.to_owned()),
            ..Self::default()
        }
    }

    pub fn of(input: &Value) -> Self {
        let string = |key: &str| input[key].as_str().map(str::to_owned);
        Self {
            project_id: string("projectId"),
            project_ids: input["projectIds"].as_array().map(|ids| {
                ids.iter()
                    .filter_map(|id| id.as_str().map(str::to_owned))
                    .collect()
            }),
            host: string("host"),
        }
    }
}

type SharedRead = Shared<BoxFuture<'static, Read<Arc<WorkspaceProjects>>>>;

/// `sharedProjectReads`. Tasks started inside the scope keep it, so it is closed, not just
/// dropped, when the scope ends.
#[derive(Default)]
pub struct SharedProjectReads {
    closed: AtomicBool,
    reads: Mutex<HashMap<String, SharedRead>>,
}

struct CloseOnDrop(Arc<SharedProjectReads>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.closed.store(true, AtomicOrdering::SeqCst);
        lock(&self.0.reads).clear();
    }
}

/// `Effect.forEach(items, run, { concurrency: REPOSITORY_CONCURRENCY })`.
pub async fn for_each<T, F>(items: Vec<T>, run: impl Fn(T) -> F) -> Vec<F::Output>
where
    F: Future,
{
    // Gathered first: a closure inside the stream hides that the whole is `Send`.
    let running: Vec<_> = items.into_iter().map(run).collect();
    stream::iter(running)
        .buffered(REPOSITORY_CONCURRENCY)
        .collect()
        .await
}

/// A project's `repositoryIdentity`, when it has one. Old shells were stored without a
/// `canonicalKey`, which is left empty here.
pub fn identity_of(project: &Value) -> Option<RepositoryIdentity> {
    let mut identity = project.get("repositoryIdentity")?.as_object()?.clone();
    identity.entry("canonicalKey").or_insert_with(|| json!(""));
    serde_json::from_value(Value::Object(identity)).ok()
}

pub fn selector_identity(identity: &RepositoryIdentity) -> RepositorySelectorIdentity {
    RepositorySelectorIdentity {
        provider: identity.provider.clone(),
        display_name: identity.display_name.clone(),
        owner: identity.owner.clone(),
        name: identity.name.clone(),
    }
}

pub fn host_identity(identity: &RepositoryIdentity) -> ChangeRequestHostIdentity {
    ChangeRequestHostIdentity {
        canonical_key: Some(identity.canonical_key.clone()).filter(|key| !key.is_empty()),
        locator: Some(ChangeRequestHostLocator {
            remote_url: identity.locator.remote_url.clone(),
        }),
        web_url: identity.web_url.clone(),
    }
}

#[derive(Clone)]
struct Candidate {
    workspace_root: String,
    context: SourceControlProviderContext,
}

/// Where a remote is served from; no host when nobody could name it.
#[derive(Debug, Clone)]
struct RemoteHost {
    kind: String,
    host: Option<String>,
}

impl PullRequestService {
    pub(super) fn change_request_host(
        &self,
        identity: &RepositoryIdentity,
        kind: Option<&str>,
    ) -> String {
        self.0
            .dependencies
            .definitions
            .change_request_host(Some(&host_identity(identity)), kind)
            .unwrap_or_default()
    }

    /// `resolveRemoteHosts`: where each project's remote is served from, by the remote's recognised
    /// base URL. A remote no definition placed is identified by the hosting CLIs, and a host whose
    /// remotes may not name its web server says which one does. One project per base URL and
    /// transport answers for all of them.
    async fn resolve_remote_hosts(
        &self,
        projects: &[Value],
        filter: &ProjectFilter,
    ) -> HashMap<String, RemoteHost> {
        let definitions = &self.0.dependencies.definitions;
        let providers = &self.0.dependencies.source_control_providers;
        let wanted_host = filter.host.as_ref().map(|host| host.to_lowercase());
        let mut candidates_by_key: IndexMap<String, Vec<Candidate>> = IndexMap::new();
        for project in projects {
            if filter
                .project_id
                .as_ref()
                .is_some_and(|id| id != text(project, "id"))
            {
                continue;
            }
            let Some(identity) = identity_of(project) else {
                continue;
            };
            let Some(kind) = identity.provider.clone() else {
                continue;
            };
            if definitions
                .repository_selector(Some(&selector_identity(&identity)))
                .is_none()
            {
                continue;
            }
            if kind != "unknown" && !providers.resolves_remote_web_host(&kind).await {
                continue;
            }
            let remote_url = &identity.locator.remote_url;
            let ssh = is_ssh_remote_url(remote_url);
            let host = self.change_request_host(&identity, Some("unknown"));
            if let Some(wanted) = &wanted_host
                && host != "unknown"
                && host != *wanted
                && http_remote_host(remote_url).as_ref() != Some(wanted)
                && !ssh
            {
                continue;
            }
            let Some(recognized) = definitions.recognize_remote(remote_url) else {
                continue;
            };
            let key = remote_host_key(&recognized, remote_url);
            let provider = if kind == "unknown" {
                recognized
            } else {
                SourceControlProviderInfo { kind, ..recognized }
            };
            candidates_by_key.entry(key).or_default().push(Candidate {
                workspace_root: text(project, "workspaceRoot").to_owned(),
                context: SourceControlProviderContext {
                    provider,
                    remote_name: identity.locator.remote_name.clone(),
                    remote_url: remote_url.clone(),
                    requested_host: filter.host.clone().filter(|_| ssh),
                },
            });
        }
        let resolved = for_each(
            candidates_by_key.into_iter().collect(),
            |(key, candidates)| {
                let service = self.clone();
                async move { (key, service.resolve_remote_host(candidates).await) }
            },
        )
        .await;
        resolved
            .into_iter()
            .filter_map(|(key, resolved)| Some((key, resolved?)))
            .collect()
    }

    /// `resolveRemoteHost`: an SSH remote whose web host one checkout could not name may be named
    /// by the next; a kind found without a host still stands if none can.
    async fn resolve_remote_host(&self, candidates: Vec<Candidate>) -> Option<RemoteHost> {
        let mut fallback = None;
        for candidate in candidates {
            let ssh = is_ssh_remote_url(&candidate.context.remote_url);
            let Some(resolved) = self.resolve_candidate(candidate).await else {
                continue;
            };
            if resolved.host.is_some() || !ssh {
                return Some(resolved);
            }
            fallback.get_or_insert(resolved);
        }
        fallback
    }

    async fn resolve_candidate(&self, candidate: Candidate) -> Option<RemoteHost> {
        let providers = Arc::clone(&self.0.dependencies.source_control_providers);
        let Candidate {
            workspace_root,
            context,
        } = candidate;
        let (context, discovered) = if context.provider.kind == "unknown" {
            let found = providers.resolve_handle(&workspace_root, &context).await;
            let found = found.ok().flatten()?;
            if found.provider.kind == "unknown" {
                return None;
            }
            (found, true)
        } else {
            (context, false)
        };
        let resolve_context: ResolveContext = if discovered {
            // A remote discovery just placed is not looked up a second time.
            let found = context.clone();
            Arc::new(move |_, _| Box::pin(std::future::ready(Ok(Some(found.clone())))))
        } else {
            let providers = Arc::clone(&providers);
            Arc::new(move |cwd, context| providers.resolve_handle(cwd, context))
        };
        let kind = context.provider.kind.clone();
        let host = providers
            .resolve_remote_web_host(&kind, &workspace_root, context, resolve_context)
            .await
            .unwrap_or_default();
        Some(RemoteHost { kind, host })
    }

    /// `listWorkspaceProjects`.
    pub(super) async fn list_workspace_projects(
        &self,
        filter: ProjectFilter,
    ) -> Read<Arc<WorkspaceProjects>> {
        let shared = caller()
            .shared_project_reads
            .filter(|shared| !shared.closed.load(AtomicOrdering::SeqCst));
        let Some(shared) = shared else {
            return self.read_workspace_projects(filter).await;
        };
        let key = json!([filter.project_id, filter.project_ids, filter.host]).to_string();
        let read = {
            let mut reads = lock(&shared.reads);
            match reads.get(&key) {
                Some(read) => read.clone(),
                None => {
                    let service = self.clone();
                    let read = async move { service.read_workspace_projects(filter).await }
                        .boxed()
                        .shared();
                    reads.insert(key, read.clone());
                    read
                }
            }
        };
        read.await
    }

    /// `withSharedProjectReads`: project and remote lookups inside `work` read once per filter.
    pub async fn with_shared_project_reads<F: Future>(&self, work: F) -> F::Output {
        let shared = Arc::new(SharedProjectReads::default());
        let _closes = CloseOnDrop(Arc::clone(&shared));
        let mut context = caller();
        context.shared_project_reads = Some(shared);
        with_caller(context, work).await
    }

    /// `readWorkspaceProjects`.
    async fn read_workspace_projects(&self, filter: ProjectFilter) -> Read<Arc<WorkspaceProjects>> {
        let dependencies = &self.0.dependencies;
        let settings = (dependencies.get_settings)().await.map_err(|error| {
            operation_error_caused_by(
                "readSettings",
                "Source control repository access settings could not be read.",
                error,
            )
        })?;
        let projects = match &filter.project_id {
            None => {
                dependencies
                    .projects
                    .list_shells(filter.project_ids.clone())
                    .await
            }
            Some(id) => dependencies
                .projects
                .get_shell(id.clone())
                .await
                .map(|shell| shell.into_iter().collect()),
        };
        let projects = projects.map_err(|error| {
            operation_error_caused_by("listProjects", "The project list could not be read.", error)
        })?;
        let projects = for_each(projects, |mut project| {
            let resolve = Arc::clone(&dependencies.resolve_repository_identity);
            async move {
                if project.get("repositoryIdentity").is_none_or(Value::is_null) {
                    let identity = resolve(text(&project, "workspaceRoot").to_owned()).await;
                    project["repositoryIdentity"] = identity.unwrap_or(Value::Null);
                }
                let paths: Vec<String> = project["trackedFolders"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|folder| folder["path"].as_str().map(str::to_owned))
                    .collect();
                let mut tracked = Vec::new();
                for path in paths {
                    if let Some(identity) = resolve(path).await {
                        tracked.push(serde_json::to_value(identity).unwrap_or(Value::Null));
                    }
                }
                if !tracked.is_empty() {
                    project["trackedRepositories"] = json!(tracked);
                }
                project
            }
        })
        .await;
        let remote_hosts = self.resolve_remote_hosts(&projects, &filter).await;
        Ok(Arc::new(self.place_projects(
            projects,
            &filter,
            &settings,
            &remote_hosts,
        )))
    }

    pub(super) fn limited(&self, api: Arc<dyn PullRequestProviderApi>, host: &str) -> HostApi {
        HostApi {
            api,
            host: host.to_owned(),
            limits: Arc::clone(&self.0.dependencies.rate_limits),
            viewer_allows_pause: false,
        }
    }

    fn place_projects(
        &self,
        projects: Vec<Value>,
        filter: &ProjectFilter,
        settings: &serde_json::Map<String, Value>,
        remote_hosts: &HashMap<String, RemoteHost>,
    ) -> WorkspaceProjects {
        let definitions = &self.0.dependencies.definitions;
        let app_signed_in_hosts = github_app_sign_in_hosts(settings);
        let wanted_host = filter.host.as_ref().map(|host| host.to_lowercase());
        let mut placed = WorkspaceProjects {
            projects: Vec::new(),
            supported: Vec::new(),
            unimplemented: Vec::new(),
            repository_access: Vec::new(),
            viewer_roots: Default::default(),
            refined_project_ids_by_host: Default::default(),
        };
        let mut seen = HashSet::new();
        let mut checkouts = Vec::new();
        for project in &projects {
            checkouts.push(project.clone());
            let tracked = project["trackedRepositories"].as_array();
            for (index, identity) in tracked.into_iter().flatten().enumerate() {
                let Some(path) = project["trackedFolders"]
                    .get(index)
                    .and_then(|folder| folder["path"].as_str())
                else {
                    continue;
                };
                let mut checkout = project.clone();
                checkout["workspaceRoot"] = json!(path);
                checkout["repositoryIdentity"] = identity.clone();
                if let Some(fields) = checkout.as_object_mut() {
                    fields.remove("trackedRepositories");
                    fields.remove("trackedFolders");
                }
                checkouts.push(checkout);
            }
        }
        for project in &checkouts {
            let id = text(project, "id");
            if filter
                .project_id
                .as_ref()
                .is_some_and(|wanted| wanted != id)
                || filter
                    .project_ids
                    .as_ref()
                    .is_some_and(|ids| !ids.iter().any(|wanted| wanted == id))
            {
                continue;
            }
            let Some(identity) = identity_of(project) else {
                continue;
            };
            let Some(repository) =
                definitions.repository_selector(Some(&selector_identity(&identity)))
            else {
                continue;
            };
            let Some(stored_kind) = identity.provider.clone() else {
                continue;
            };
            let remote_url = &identity.locator.remote_url;
            let remote = definitions
                .recognize_remote(remote_url)
                .and_then(|recognized| remote_hosts.get(&remote_host_key(&recognized, remote_url)));
            let kind = remote.map_or(stored_kind, |remote| remote.kind.clone());
            let host = remote
                .and_then(|remote| remote.host.clone())
                .unwrap_or_else(|| self.change_request_host(&identity, Some(&kind)));
            if wanted_host.as_ref().is_some_and(|wanted| *wanted != host) {
                continue;
            }
            let lowered_host = host.to_lowercase();
            if kind == "github"
                && app_signed_in_hosts.contains(&lowered_host)
                && !is_repository_authorized(
                    settings
                        .get("sourceControlAuthorizedRepositories")
                        .and_then(|authorized| authorized.get(&lowered_host)),
                    &repository,
                )
            {
                placed.repository_access.push(json!({
                    "projectId": id,
                    "projectTitle": project["title"],
                    "message": format!("{repository} is not authorized for the GitHub App."),
                    "repository": repository,
                    "reason": "repository-not-authorized",
                }));
                continue;
            }
            if host != self.change_request_host(&identity, identity.provider.as_deref()) {
                placed
                    .refined_project_ids_by_host
                    .entry(host.clone())
                    .or_default()
                    .push(id.to_owned());
            }
            let api = self
                .0
                .dependencies
                .registry
                .get(&kind)
                .filter(|api| api.serves_host(&host));
            if api.is_some() {
                let root = text(project, "workspaceRoot").to_owned();
                let roots = placed.viewer_roots.entry(host.clone()).or_default();
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
            let repository_key = api
                .as_ref()
                .filter(|_| !identity.canonical_key.is_empty())
                .and_then(|api| api.repository_key(&identity.canonical_key));
            let key = list_cursor_key(&host, repository_key.as_deref().unwrap_or(&repository));
            if !seen.insert(key.clone()) {
                continue;
            }
            let Some(api) = api else {
                match placed
                    .unimplemented
                    .iter_mut()
                    .find(|(counted, _, _)| *counted == host)
                {
                    Some((_, _, count)) => *count += 1,
                    None => placed.unimplemented.push((host, kind, 1)),
                }
                continue;
            };
            placed.supported.push(SupportedProject {
                cursor_key: key,
                project: project.clone(),
                api: self.limited(api, &host),
                kind,
                remote: repository_key.clone().unwrap_or_else(|| {
                    definitions.repository_key_from_remote(&format!("https://{host}/{repository}"))
                }),
                repository_key: repository_key
                    .map(|key| definitions.canonical_repository_key(&key.to_lowercase())),
                repository,
                host,
            });
        }
        placed.projects = projects;
        placed
    }
}

#[cfg(test)]
#[path = "filter_options_limit_tests.rs"]
mod filter_options_limit_tests;
