#![allow(dead_code)]
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/pullRequest/PullRequestService.ts`, part 4: which project a reference
//! is read through, who the viewer is, and what a list row holds.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use futures::stream::{self, BoxStream, StreamExt};
use indexmap::IndexSet;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::effect_cache::{Read, lock};
use super::filter_options_limit::{ProjectFilter, for_each, identity_of};
use super::provider_api::{ProviderMethod, PullRequestProviderApi};
use super::pull_request_merge_event::{PullRequestService, VIEWER_CACHE_TTL};
use super::verdict_labels::{
    ListCursor, SupportedProject, copy_fields, list_cursor_key, operation_error,
    operation_error_caused_by, optional_text, parse_list_cursor, provider_detail, text,
    to_pull_request_error, unavailable_error,
};
use crate::forge::source_control_core::server_source_control_rate_limit::RateLimitKey;
use crate::server_pull_request_provider::PullRequestProviderError;

/// `ResolvedViewer`.
#[derive(Debug, Clone)]
pub struct ResolvedViewer {
    pub host: String,
    pub kind: String,
    pub viewer: Option<String>,
    pub error: Option<PullRequestProviderError>,
}

/// `resolvePullRequestAuthorFilter` in `packages/contracts/src/pullRequest.ts`.
pub fn resolve_pull_request_author_filter(author: &str, viewer: &str) -> String {
    let trimmed = js_trim(author);
    let me = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if !me.eq_ignore_ascii_case("me") || js_trim(viewer).is_empty() {
        trimmed.to_owned()
    } else {
        viewer.to_owned()
    }
}

/// `matchesPullRequestAssignee`: a row whose host does not name its assignees counts as assigned
/// to nobody.
pub fn matches_pull_request_assignee(assignees: &Value, assignee: Option<&str>) -> bool {
    let Some(assignee) = assignee else {
        return true;
    };
    let login = js_trim(assignee).to_lowercase();
    assignees.as_array().is_some_and(|actors| {
        actors
            .iter()
            .any(|actor| text(actor, "login").to_lowercase() == login)
    })
}

/// `matchesRowFilters`. A host that does not summarise reviews or checks is not judged on them.
pub fn matches_row_filters(item: &Value, filters: Option<&Value>, viewer: &str) -> bool {
    let Some(filters) = filters else {
        return true;
    };
    let labels: HashSet<String> = item["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|label| js_trim(text(label, "name")).to_lowercase())
        .collect();
    let holds = |label: &Value| {
        label
            .as_str()
            .is_some_and(|label| labels.contains(&js_trim(label).to_lowercase()))
    };
    let draft = optional_text(filters, "draft")
        .is_none_or(|draft| item["isDraft"] == json!(draft == "only"));
    let review = optional_text(filters, "review").is_none_or(|wanted| {
        item.get("reviewDecision").is_none_or(|decision| {
            match wanted {
                "none" => decision.is_null(),
                // Nobody decided yet, whether or not the host requires a review.
                "undecided" => decision != "approved" && decision != "changes-requested",
                _ => decision == wanted,
            }
        })
    });
    let checks = optional_text(filters, "checks")
        .is_none_or(|wanted| item.get("checksState").is_none_or(|state| state == wanted));
    let labelled = filters["labels"].as_array().is_none_or(|groups| {
        groups.iter().all(|group| {
            group
                .as_array()
                .is_some_and(|names| names.iter().any(holds))
        })
    });
    let excluded = filters["excludedLabels"]
        .as_array()
        .is_some_and(|names| names.iter().any(holds));
    let author = optional_text(filters, "author").is_none_or(|author| {
        optional_text(&item["author"], "login").is_some_and(|login| {
            login.to_lowercase()
                == resolve_pull_request_author_filter(author, viewer).to_lowercase()
        })
    });
    draft
        && review
        && checks
        && labelled
        && !excluded
        && matches_pull_request_assignee(&item["assignees"], optional_text(filters, "assignee"))
        && author
}

/// `toEntry`: the `PullRequestListEntry` of a provider's row.
pub fn to_entry(project: &SupportedProject, item: &Value, viewer: &str, observed_at: i64) -> Value {
    let viewer = viewer.to_lowercase();
    let own =
        optional_text(&item["author"], "login").is_some_and(|login| login.to_lowercase() == viewer);
    let requested = item["reviewRequestLogins"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|login| {
            login
                .as_str()
                .is_some_and(|login| login.to_lowercase() == viewer)
        });
    let mut entry = json!({});
    copy_fields(item, &mut entry, &["stack"]);
    entry["provider"] = json!(project.api.kind());
    entry["host"] = json!(project.host);
    entry["projectId"] = json!(project.id());
    entry["projectTitle"] = json!(project.title());
    entry["repository"] = json!(project.repository);
    copy_fields(
        item,
        &mut entry,
        &[
            "number",
            "title",
            "url",
            "author",
            "headBranch",
            "baseBranch",
            "state",
            "isDraft",
            "mergeability",
            "rebaseRequired",
            "additions",
            "deletions",
            "createdAt",
            "updatedAt",
        ],
    );
    entry["observedAt"] = json!(observed_at);
    if !item["checksState"].is_null() {
        entry["checksState"] = item["checksState"].clone();
    }
    copy_fields(item, &mut entry, &["visibility"]);
    entry["viewerReviewRequested"] = json!(!own && requested);
    copy_fields(item, &mut entry, &["assignees", "labels"]);
    if !item["reviewDecision"].is_null() {
        entry["reviewDecision"] = item["reviewDecision"].clone();
    }
    entry
}

/// `decodeCursors`: `None` for a first page.
pub fn decode_cursors(input: &Value) -> Read<Option<BTreeMap<String, ListCursor>>> {
    let Some(cursors) = input.get("cursors").and_then(Value::as_object) else {
        return Ok(None);
    };
    let mut decoded = BTreeMap::new();
    for (key, raw) in cursors {
        let cursor = raw.as_str().and_then(parse_list_cursor).ok_or_else(|| {
            operation_error(
                "list",
                "The list could not be carried on from where it left off.",
            )
        })?;
        decoded.insert(key.clone(), cursor);
    }
    Ok(Some(decoded))
}

impl PullRequestService {
    pub(super) fn provider_of(&self, kind: &str) -> Option<Arc<dyn PullRequestProviderApi>> {
        self.0.dependencies.registry.get(kind)
    }

    /// `toPullRequestError(operation)`.
    pub(super) fn failed(&self, operation: &str, error: &PullRequestProviderError) -> Value {
        to_pull_request_error(&|kind| self.provider_of(kind), operation, error)
    }

    pub(super) fn detail_of(&self, error: &PullRequestProviderError) -> String {
        provider_detail(&|kind| self.provider_of(kind), error)
    }

    /// Calls the project's host, naming `operation` in the error.
    pub(super) async fn ask(
        &self,
        project: &SupportedProject,
        method: ProviderMethod,
        input: Value,
        operation: &str,
    ) -> Read<Value> {
        project
            .api
            .call(method, input)
            .await
            .map_err(|error| self.failed(operation, &error))
    }

    /// `requireProject`. Azure derives the organization from the checkout, so the repository must
    /// match.
    pub(super) async fn require_project(&self, reference: &Value) -> Read<SupportedProject> {
        let project_id = text(reference, "projectId");
        let own = self
            .list_workspace_projects(ProjectFilter::project(project_id))
            .await?
            .supported
            .first()
            .cloned();
        let repository = js_trim(text(reference, "repository"));
        let host = optional_text(reference, "host").map(|host| js_trim(host).to_lowercase());
        let same_repository = |candidate: &SupportedProject| {
            candidate.repository.to_lowercase() == repository.to_lowercase()
        };
        if let Some(own) = &own
            && same_repository(own)
            && host.as_ref().is_none_or(|host| *host == own.host)
        {
            return Ok(own.clone());
        }
        let Some(host) = host else {
            return Err(if own.is_none() {
                unavailable_error("provider-unsupported")
            } else {
                operation_error(
                    "resolveRepository",
                    "The change request does not belong to the selected project.",
                )
            });
        };
        let definitions = &self.0.dependencies.definitions;
        let reference_key = format!("{host}/{repository}").to_lowercase();
        let repository_key = definitions.canonical_repository_key(&reference_key);
        // A host that spells one repository several ways (Azure's SSH and legacy clone hosts) can
        // differ from the browser URL's host, so its checkouts are not narrowed by host.
        let spelled_several_ways = definitions.find_by_repository_key(&reference_key).is_some();
        let filter = if spelled_several_ways {
            ProjectFilter::default()
        } else {
            ProjectFilter::host(&host)
        };
        let workspace = self.list_workspace_projects(filter).await?;
        let on_host = || {
            workspace
                .supported
                .iter()
                .filter(|candidate| candidate.host == host && candidate.repository_key.is_none())
        };
        let route = workspace
            .supported
            .iter()
            .find(|candidate| candidate.repository_key.as_ref() == Some(&repository_key))
            .or_else(|| on_host().find(|candidate| same_repository(candidate)))
            .or_else(|| on_host().next());
        let Some(route) = route else {
            return self
                .without_checkout(project_id, &host, repository, &reference_key)
                .await;
        };
        let mut route = route.clone();
        if route.repository_key.is_none() && !same_repository(&route) {
            route.repository = repository.to_owned();
            route.remote =
                definitions.repository_key_from_remote(&format!("https://{host}/{repository}"));
        }
        Ok(route)
    }

    /// A reference on a host no project has a checkout on.
    async fn without_checkout(
        &self,
        project_id: &str,
        host: &str,
        repository: &str,
        reference_key: &str,
    ) -> Read<SupportedProject> {
        let definitions = &self.0.dependencies.definitions;
        let public_kind = definitions
            .find_by_public_host(host)
            .map(|definition| definition.definition().kind.clone());
        let public_api = public_kind
            .as_deref()
            .and_then(|kind| self.provider_of(kind))
            .filter(|api| api.reads_public_host_without_checkout());
        if let (Some(kind), Some(api)) = (&public_kind, public_api) {
            let selected = self
                .0
                .dependencies
                .projects
                .get_shell(project_id.to_owned())
                .await
                .map_err(|cause| {
                    operation_error_caused_by(
                        "resolveRepository",
                        "The selected project could not be read.",
                        cause,
                    )
                })?;
            if let Some(project) = selected {
                return Ok(SupportedProject {
                    cursor_key: list_cursor_key(host, repository),
                    project,
                    api: self.limited(api, host),
                    kind: kind.clone(),
                    repository: repository.to_owned(),
                    host: host.to_owned(),
                    remote: definitions
                        .repository_key_from_remote(&format!("https://{host}/{repository}")),
                    repository_key: None,
                });
            }
        }
        let owner = public_kind.or_else(|| {
            definitions
                .find_by_repository_key(reference_key)
                .map(|definition| definition.definition().kind.clone())
        });
        let readable = owner
            .and_then(|kind| self.provider_of(&kind))
            .filter(|api| !api.reads_public_host_without_checkout() && api.serves_host(host));
        let Some(readable) = readable else {
            return Err(unavailable_error("provider-unsupported"));
        };
        let mut error = unavailable_error("repository-without-project");
        // Without repository keys, any checkout on the host routes the read.
        if readable.keys_repositories() {
            error["repository"] = json!(repository);
        } else {
            error["host"] = json!(host);
        }
        Err(error)
    }

    /// `canonicalRef`: `input` with the project, host and repository it is read through.
    pub(super) async fn canonical_ref(&self, input: &Value) -> Read<Value> {
        let project = self.require_project(input).await?;
        let mut reference = input.clone();
        reference["projectId"] = json!(project.id());
        reference["host"] = json!(project.host);
        reference["repository"] = json!(project.repository);
        Ok(reference)
    }

    /// `servesProject`. A failed read keeps the tools: their calls report the failure.
    pub async fn serves_project(&self, project_id: &str) -> bool {
        self.list_workspace_projects(ProjectFilter::project(project_id))
            .await
            .map_or(true, |workspace| !workspace.supported.is_empty())
    }

    /// Every project, each with its repository identity, as `ProjectService.listShells`.
    pub async fn project_shells(&self) -> Read<Vec<Value>> {
        let workspace = self
            .list_workspace_projects(ProjectFilter::default())
            .await?;
        Ok(workspace.projects.clone())
    }

    /// `addressedProject`.
    pub async fn addressed_project(&self, project_id: &str) -> Read<Option<Value>> {
        let workspace = self
            .list_workspace_projects(ProjectFilter::project(project_id))
            .await?;
        let Some(root) = workspace
            .projects
            .iter()
            .find(|project| text(project, "id") == project_id)
            .cloned()
        else {
            return Ok(None);
        };
        let root_workspace = text(&root, "workspaceRoot").to_owned();
        let mut project = root;
        let mut own_identity = None;
        let mut tracked = Vec::new();
        for candidate in &workspace.supported {
            let Some(stored) = candidate
                .project
                .get("repositoryIdentity")
                .filter(|identity| !identity.is_null())
            else {
                continue;
            };
            let mut identity = stored.clone();
            if identity["provider"] != json!(candidate.kind) {
                identity["provider"] = json!(candidate.kind);
            }
            if text(&candidate.project, "workspaceRoot") == root_workspace {
                own_identity = Some(identity);
            } else {
                tracked.push(identity);
            }
        }
        if let Some(identity) = own_identity {
            project["repositoryIdentity"] = identity;
        }
        if !tracked.is_empty() {
            project["trackedRepositories"] = json!(tracked);
        }
        Ok(Some(project))
    }

    /// `changes`: emits when the host reports a change; empty where the host has no event feed.
    pub fn changes(&self, input: &Value) -> BoxStream<'static, ()> {
        let service = self.clone();
        let input = input.clone();
        stream::once(async move {
            let feed = service
                .require_project(&input)
                .await
                .ok()
                .and_then(|project| {
                    // A long-lived feed, not a read: the quota guard would hold its lease for hours.
                    project
                        .api
                        .api
                        .change_request_events(project.change_request_ref(&input))
                });
            feed.unwrap_or_else(|| stream::empty().boxed())
        })
        .flatten()
        .boxed()
    }

    /// `viewerPermissionsOf`. Access can change after page load, so every write checks again.
    pub(super) async fn viewer_permissions_of(
        &self,
        project: &SupportedProject,
        reference: &Value,
        operation: &str,
        include_update_branch: bool,
    ) -> Read<Value> {
        let mut input = project.change_request_ref(reference);
        input["includeUpdateBranch"] = json!(include_update_branch);
        self.ask(
            project,
            ProviderMethod::GetViewerPermissions,
            input,
            operation,
        )
        .await
    }

    /// The lookup of `viewerFlights`: the first checkout of the host that answers.
    async fn look_up_viewer(
        &self,
        host: String,
        kind: String,
        roots: Vec<String>,
    ) -> Read<ResolvedViewer> {
        let Some(registered) = self.provider_of(&kind) else {
            return Err(operation_error(
                "getViewer",
                &format!("Missing pull request provider: {kind}"),
            ));
        };
        let mut api = self.limited(registered, &host);
        api.viewer_allows_pause = true;
        let mut resolved = ResolvedViewer {
            host: host.clone(),
            kind,
            viewer: None,
            error: None,
        };
        for cwd in roots {
            let input = json!({ "cwd": cwd, "host": host });
            match api.call(ProviderMethod::GetViewer, input).await {
                Ok(viewer) => {
                    resolved.viewer = Some(viewer.as_str().unwrap_or_default().to_owned());
                    resolved.error = None;
                    lock(&self.0.viewers_by_host).insert(host, (self.now(), resolved.clone()));
                    break;
                }
                Err(error) => resolved.error = Some(error),
            }
        }
        Ok(resolved)
    }

    async fn resolve_viewer(
        &self,
        host: String,
        kind: String,
        roots: Vec<String>,
        allow_paused: bool,
    ) -> ResolvedViewer {
        let held = lock(&self.0.viewers_by_host).get(&host).cloned();
        if let Some((at, viewer)) = held
            && self.now() - at <= VIEWER_CACHE_TTL
        {
            return viewer;
        }
        let unread = |error| ResolvedViewer {
            host: host.clone(),
            kind: kind.clone(),
            viewer: None,
            error: Some(error),
        };
        // Checked outside the shared lookup, so background reads cannot spawn repeated failing
        // CLIs and extend the pause.
        if !allow_paused {
            let key = RateLimitKey {
                provider: kind.clone(),
                host: host.clone(),
            };
            let scope = super::caller_context::verified_credential()
                .map(|credential| credential.credential_scope.clone())
                .unwrap_or_default();
            let interactive =
                crate::forge::source_control_core::server_source_control_rate_limit::is_interactive(
                );
            if let Err(error) = self
                .0
                .dependencies
                .rate_limits
                .check(&key, interactive, &scope)
            {
                return unread(PullRequestProviderError {
                    provider: kind.clone(),
                    operation: "getViewer".to_owned(),
                    reason: "rate-limited".to_owned(),
                    detail: error.detail(),
                    retry_at: Some(error.retry_at as f64),
                    access_hint: None,
                    cause: Some(error.message()),
                });
            }
        }
        let roots: Vec<String> = roots
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let key = json!([host, kind, roots]).to_string();
        // Share cold-page lookups briefly; keep failures retryable.
        let time_to_live = |viewer: &ResolvedViewer| i64::from(viewer.error.is_none()) * 1_000;
        let service = self.clone();
        let (wanted_host, wanted_kind) = (host.clone(), kind.clone());
        let answer = self
            .0
            .caches
            .viewer_flights
            .get(&key, time_to_live, move || async move {
                service
                    .look_up_viewer(wanted_host, wanted_kind, roots)
                    .await
            })
            .await;
        answer.unwrap_or_else(|error| {
            unread(PullRequestProviderError {
                provider: kind.clone(),
                operation: "getViewer".to_owned(),
                reason: "failed".to_owned(),
                detail: text(&error, "detail").to_owned(),
                retry_at: None,
                access_hint: None,
                cause: None,
            })
        })
    }

    /// `resolveViewers`: one viewer for each host of `projects`, in their order.
    pub(super) async fn resolve_viewers(
        &self,
        projects: &[SupportedProject],
        viewer_roots: &BTreeMap<String, Vec<String>>,
        allow_paused: bool,
    ) -> Vec<ResolvedViewer> {
        let hosts: IndexSet<&String> = projects.iter().map(|project| &project.host).collect();
        let lookups: Vec<(String, String, Vec<String>)> = hosts
            .into_iter()
            .filter_map(|host| {
                let on_host = || projects.iter().filter(|project| project.host == *host);
                let kind = on_host().next()?.api.kind().to_owned();
                // Deduplicated checkouts too: one unreadable worktree must not mark the whole host
                // signed out.
                let roots = viewer_roots.get(host).cloned().unwrap_or_else(|| {
                    on_host()
                        .map(|project| project.workspace_root().to_owned())
                        .collect()
                });
                Some((host.clone(), kind, roots))
            })
            .collect();
        for_each(lookups, |(host, kind, roots)| {
            let service = self.clone();
            async move {
                service
                    .resolve_viewer(host, kind, roots, allow_paused)
                    .await
            }
        })
        .await
    }
}

#[cfg(test)]
#[path = "reference_key_tests.rs"]
mod reference_key_tests;
