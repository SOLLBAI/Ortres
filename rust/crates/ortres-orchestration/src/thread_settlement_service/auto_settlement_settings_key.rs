//! The settings that settlement reads, and one sweep over the candidates.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use futures::future::BoxFuture;
use ortres_shared::js_text::locale_compare;
use ortres_shared::project_settings::resolve_project_settings;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_pull_requests::{thread_pull_requests_of, visible_thread_pull_requests};
use serde_json::{Map, Value, json};

use super::full_sweeps::Settlement;
use super::inputs::{BranchPullRequestOptions, PullRequestMergeEvent};
use super::{
    AutoSettlementSettings, SettlementPullRequest, branch_pull_request_key,
    is_auto_settlement_candidate, pull_request_matches_project, resolve_auto_settlement_at,
    thread_activity_at_ms, to_millis,
};
use crate::no_pull_request_rechecks::BranchActivity;
use crate::orchestrator::helpers::{list, text};
use crate::pull_request_sync_reactor::SummaryOptions;
use crate::pull_request_sync_reactor::support::{Failure, caught, for_each, link_key_of};
use crate::pull_request_sync_reactor::{
    QUIET_AFTER_MS, QUIET_SYNC_INTERVAL_MS, SourceControlDefinitions,
};

const ON_MERGE: &str = "sidebarAutoSettleOnMerge";
const AFTER_DAYS: &str = "sidebarAutoSettleAfterDays";
const KEEP_PULL_REQUESTS: &str = "sidebarAutoSettleKeepPullRequests";

/// How many threads, folders or lookups one sweep works on at a time.
const CONCURRENCY: usize = 8;

fn project_overrides(settings: &ServerSettings) -> impl Iterator<Item = (&String, &Value)> {
    settings
        .get("projectSettingsOverrides")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
}

pub(super) fn auto_settlement_configured(settings: &ServerSettings) -> bool {
    let settles = |settings: &Map<String, Value>| {
        settings.get(ON_MERGE) == Some(&Value::Bool(true))
            || settings.get(AFTER_DAYS).is_some_and(|days| !days.is_null())
    };
    settles(settings)
        || project_overrides(settings).any(|(_, entry)| entry.as_object().is_some_and(settles))
}

/// `autoSettlementSettingsKey`: changes whenever a sweep could decide otherwise.
pub fn auto_settlement_settings_key(settings: &ServerSettings) -> String {
    const KEYS: [&str; 3] = [ON_MERGE, AFTER_DAYS, KEEP_PULL_REQUESTS];
    let mut overrides: Vec<(&String, &Value)> = project_overrides(settings)
        .filter(|(_, entry)| KEYS.iter().any(|key| entry.get(key).is_some()))
        .collect();
    overrides.sort_by(|(left, _), (right, _)| locale_compare(left, right));
    let overrides: Vec<Value> = overrides
        .into_iter()
        .map(|(project_id, entry)| {
            let [on_merge, after_days, keep_pull_requests] =
                KEYS.map(|key| entry.get(key).cloned().unwrap_or_else(|| json!("inherit")));
            json!([project_id, on_merge, after_days, keep_pull_requests])
        })
        .collect();
    let [on_merge, after_days, keep_pull_requests] =
        KEYS.map(|key| settings.get(key).cloned().unwrap_or_default());
    json!([on_merge, after_days, keep_pull_requests, overrides]).to_string()
}

/// `resolveProjectSettings(settings, projectId).settings`, as far as a decision reads it. It keeps
/// the answers, because resolving copies all settings and a sweep asks once per thread.
struct ProjectSettings<'a> {
    settings: &'a ServerSettings,
    resolved: HashMap<String, AutoSettlementSettings>,
}

impl<'a> ProjectSettings<'a> {
    fn new(settings: &'a ServerSettings) -> Self {
        Self {
            settings,
            resolved: HashMap::new(),
        }
    }

    fn of(&mut self, thread: &Value) -> AutoSettlementSettings {
        let project_id = text(thread, "projectId");
        *self
            .resolved
            .entry(project_id.unwrap_or_default().to_owned())
            .or_insert_with(|| {
                let settings =
                    resolve_project_settings(self.settings, project_id, None, None).settings;
                let is_on = |key: &str| settings.get(key) == Some(&Value::Bool(true));
                AutoSettlementSettings {
                    auto_settle_after_days: settings.get(AFTER_DAYS).and_then(Value::as_f64),
                    auto_settle_on_merge: is_on(ON_MERGE),
                    auto_settle_keep_pull_requests: is_on(KEEP_PULL_REQUESTS),
                }
            })
    }
}

/// `isDelegatedAppThread`.
fn is_delegated_app_thread(thread: &Value) -> bool {
    thread["lineage"]["relationshipToParent"] == "subagent" || !thread["delegatedFrom"].is_null()
}

fn thread_id_of(thread: &Value) -> &str {
    text(thread, "id").unwrap_or_default()
}

fn has_visible_links(thread: &Value) -> bool {
    !visible_thread_pull_requests(list(thread, "pullRequests")).is_empty()
}

/// `thread.linkedPullRequest ?? thread.branchPullRequest`.
fn reference_of(thread: &Value) -> Option<&Value> {
    ["linkedPullRequest", "branchPullRequest"]
        .into_iter()
        .map(|key| &thread[key])
        .find(|reference| !reference.is_null())
}

/// `quietReadKey`.
fn quiet_read_key(reference: &Value) -> String {
    let repository = text(reference, "repository").unwrap_or_default();
    format!(
        "{}\0{}\0{}",
        text(reference, "projectId").unwrap_or_default(),
        repository.to_lowercase(),
        reference["number"]
    )
}

fn is_open(pull_request: Option<&SettlementPullRequest>) -> bool {
    pull_request.is_some_and(|pull_request| pull_request.state == "open")
}

/// What `pullRequestFor` answers for the threads of one lookup.
enum Lookup {
    /// `undefined`: nothing to decide from.
    Undecided,
    /// The pull request, or that there is none.
    Decided(Option<SettlementPullRequest>),
}

/// The threads that share one lookup, by its key.
struct Group<'a> {
    key: String,
    threads: Vec<&'a Value>,
}

/// What the lookups of one sweep read.
struct Lookups<'a> {
    settlement: &'a Settlement,
    merged_pull_request: Option<&'a PullRequestMergeEvent>,
    now_ms: i64,
    projects: HashMap<&'a str, &'a Value>,
    cwd_by_thread_id: HashMap<&'a str, String>,
    /// Threads that would settle unless the lookup finds an open pull request.
    deferred: HashSet<&'a str>,
    /// The keys of the links of every thread.
    explicitly_linked: HashSet<String>,
    /// The lookups whose turn it is, or `None` when all of them are read now.
    scheduled: Option<HashSet<String>>,
}

impl Settlement {
    /// `runSweep`.
    pub(super) async fn run_sweep(
        &self,
        merged_pull_request: Option<&PullRequestMergeEvent>,
        thread_id: Option<&str>,
    ) {
        if let Err(cause) = caught(self.sweep(merged_pull_request, thread_id)).await {
            tracing::warn!(%cause, "automatic thread settlement sweep failed");
        }
    }

    async fn sweep(
        &self,
        merged_pull_request: Option<&PullRequestMergeEvent>,
        thread_id: Option<&str>,
    ) -> Result<(), Failure> {
        let services = &self.services;
        // A thread that is not a candidate now (still running) must not keep a merged PR's quiet
        // entry.
        if merged_pull_request.is_some() && thread_id.is_some() {
            self.pause_quiet_reads();
        }
        let settings = services.settings.get_settings().await?;
        let automatic_settlement_enabled = auto_settlement_configured(&settings);
        let threads = services
            .projections
            .get_settlement_candidates(thread_id)
            .await?;
        if threads.is_empty() {
            return Ok(());
        }
        let project_shells = services.projects.list_shells().await?;
        let now_ms = services.clock.now();
        self.state()
            .quiet_open_read_at
            .retain(|_, read_at_ms| now_ms - *read_at_ms < QUIET_SYNC_INTERVAL_MS);

        // Merge events resweep all candidates because unlinked threads settle through branch lookup.
        let mut project_settings = ProjectSettings::new(&settings);
        let mut deferred = HashSet::new();
        let mut candidates = Vec::new();
        let mut decisions: Vec<BoxFuture<'_, bool>> = Vec::new();
        for thread in &threads {
            let is_delegated = is_delegated_app_thread(thread);
            if !(automatic_settlement_enabled || is_delegated)
                || !is_auto_settlement_candidate(thread, now_ms)
            {
                continue;
            }
            candidates.push(thread);
            if is_delegated {
                decisions.push(Box::pin(self.settle_thread(thread, None)));
                continue;
            }
            let own_settings = project_settings.of(thread);
            // Skip no-op decisions; actual settlement still reads fresh settings before dispatch.
            let settles = resolve_auto_settlement_at(thread, None, now_ms, own_settings).is_some();
            if settles
                && own_settings.auto_settle_keep_pull_requests
                && !thread["branch"].is_null()
                && !has_visible_links(thread)
            {
                // Retention needs the branch lookup to see whether an open PR keeps this thread.
                deferred.insert(thread_id_of(thread));
                decisions.push(Box::pin(std::future::ready(true)));
            } else if settles {
                decisions.push(Box::pin(self.settle_thread(thread, None)));
            } else {
                decisions.push(Box::pin(std::future::ready(true)));
            }
        }
        let is_undecided = for_each(CONCURRENCY, decisions).await;
        let lookup_candidates: Vec<&Value> = candidates
            .into_iter()
            .zip(is_undecided)
            .filter(|(thread, is_undecided)| {
                *is_undecided
                    && !has_visible_links(thread)
                    && (!thread["branch"].is_null() || reference_of(thread).is_some())
            })
            .map(|(thread, _)| thread)
            .collect();

        let projects: HashMap<&str, &Value> = project_shells
            .iter()
            .filter_map(|project| Some((text(project, "id")?, project)))
            .collect();
        let cwd_by_thread_id = self.lookup_cwds(&lookup_candidates, &projects).await;
        if merged_pull_request.is_some() {
            // Invalidate checkout caches on merge; cached open branches would delay settlement
            // beyond this sweep.
            let cwds: HashSet<&str> = cwd_by_thread_id.values().map(String::as_str).collect();
            let mut invalidations: Vec<BoxFuture<'_, ()>> = Vec::new();
            for cwd in cwds {
                invalidations.push(services.git.invalidate_status(cwd));
            }
            for_each(CONCURRENCY, invalidations).await;
        }

        let groups = group_by_lookup(&lookup_candidates, &cwd_by_thread_id);
        // A thread with no link of its own does not settle from a pull request another thread links,
        // archived threads included.
        let mut explicitly_linked = HashSet::new();
        if !groups.is_empty() {
            let threads = services
                .projections
                .get_threads_with_pull_requests(None, true)
                .await?;
            for thread in &threads {
                for link in visible_thread_pull_requests(list(thread, "pullRequests")) {
                    explicitly_linked.insert(link_key_of(self.hosts(), &link));
                }
            }
        }
        // A merge, a shell close and a thread's own events read at once; only scheduled sweeps wait.
        let scheduled = (merged_pull_request.is_none() && thread_id.is_none()).then(|| {
            let branches: Vec<BranchActivity> = groups
                .iter()
                .filter(|group| {
                    let is_deferred = |thread: &&Value| deferred.contains(thread_id_of(thread));
                    group.key.starts_with(r#"["branch","#) && !group.threads.iter().any(is_deferred)
                })
                .map(|group| BranchActivity {
                    key: group.key.clone(),
                    activity_at_ms: group
                        .threads
                        .iter()
                        .map(|thread| thread_activity_at_ms(thread) as f64)
                        .fold(f64::NEG_INFINITY, f64::max),
                })
                .collect();
            self.state()
                .no_pull_request_rechecks
                .select(now_ms as f64, &branches)
        });
        let lookups = Lookups {
            settlement: self,
            merged_pull_request,
            now_ms,
            projects,
            cwd_by_thread_id,
            deferred,
            explicitly_linked,
            scheduled,
        };
        let mut lookups_of_groups: Vec<BoxFuture<'_, ()>> = Vec::new();
        for group in &groups {
            lookups_of_groups.push(Box::pin(lookups.settle_group(group)));
        }
        for_each(CONCURRENCY, lookups_of_groups).await;
        if thread_id.is_none() {
            let keys: HashSet<&str> = groups.iter().map(|group| group.key.as_str()).collect();
            self.state()
                .no_pull_request_rechecks
                .retain(|key| keys.contains(key));
        }
        Ok(())
    }

    fn hosts(&self) -> &dyn SourceControlDefinitions {
        &*self.services.source_control
    }

    /// Settles `thread` if it is done. Whether a lookup could still decide otherwise, which is
    /// where TypeScript returns the thread instead of `null`.
    async fn settle_thread(
        &self,
        thread: &Value,
        pull_request: Option<&SettlementPullRequest>,
    ) -> bool {
        match caught(self.try_settle_thread(thread, pull_request)).await {
            Ok(is_undecided) => is_undecided,
            Err(cause) => {
                let thread_id = thread_id_of(thread);
                tracing::warn!(thread_id, %cause, "automatic thread settlement skipped");
                false
            }
        }
    }

    async fn try_settle_thread(
        &self,
        thread: &Value,
        pull_request: Option<&SettlementPullRequest>,
    ) -> Result<bool, Failure> {
        let services = &self.services;
        let thread_id = thread_id_of(thread);
        // The store returns a subagent only once its parent is done, so it settles with the parent.
        // A task delegated from a linked environment has no parent here, so it settles once its own
        // work is done. Neither runs its own lookup.
        let settled_at = if is_delegated_app_thread(thread) {
            None
        } else {
            // thread.auto-settle does not recheck settings, so read them per decision; reads are
            // cached.
            let settings = services.settings.get_settings().await?;
            let settings = ProjectSettings::new(&settings).of(thread);
            let now_ms = services.clock.now();
            let settled_at = resolve_auto_settlement_at(thread, pull_request, now_ms, settings);
            if settled_at.is_none() {
                return Ok(true);
            }
            settled_at
        };
        // A terminal still running a program keeps its thread open; a later sweep settles it.
        if services.terminals.has_active_subprocess(thread_id).await {
            return Ok(false);
        }
        let uuid = (services.random_uuid)();
        let mut command = json!({
            "type": "thread.auto-settle",
            "commandId": format!("server:auto-settle:{thread_id}:{uuid}"),
            "threadId": thread_id,
            "snapshotAt": thread["updatedAt"],
        });
        if let Some(settled_at) = settled_at {
            command["settledAt"] = json!(format_iso_millis(settled_at));
        }
        services.orchestrator.dispatch(command).await?;
        Ok(false)
    }

    /// `lookupCwdByThreadId`.
    async fn lookup_cwds<'a>(
        &self,
        threads: &[&'a Value],
        projects: &HashMap<&'a str, &'a Value>,
    ) -> HashMap<&'a str, String> {
        let mut found: Vec<BoxFuture<'_, Option<(&'a str, String)>>> = Vec::new();
        for thread in threads.iter().copied() {
            let project = text(thread, "projectId").and_then(|id| projects.get(id).copied());
            found.push(Box::pin(async move {
                let project = project.filter(|_| !thread["branch"].is_null())?;
                let mut cwd = text(project, "workspaceRoot").unwrap_or_default();
                if let Some(worktree_path) = text(thread, "worktreePath") {
                    // A worktree folder can outlive its .git, and git there fails with
                    // not_a_repository. An unreadable .git keeps the worktree, so git fails there
                    // and the thread is skipped.
                    let git_path = Path::new(worktree_path).join(".git");
                    if self.services.files.exists(git_path).await.unwrap_or(true) {
                        cwd = worktree_path;
                    }
                }
                Some((thread_id_of(thread), cwd.to_owned()))
            }));
        }
        for_each(CONCURRENCY, found)
            .await
            .into_iter()
            .flatten()
            .collect()
    }
}

/// `lookupKey`: threads with the same one share an answer.
fn lookup_key(thread: &Value, cwd_by_thread_id: &HashMap<&str, String>) -> String {
    let thread_id = thread_id_of(thread);
    let cwd = cwd_by_thread_id.get(thread_id);
    let key = if let Some(reference) = reference_of(thread) {
        let kind = if thread["linkedPullRequest"].is_null() {
            "branch-reference"
        } else {
            "linked"
        };
        json!([
            kind,
            reference["projectId"],
            reference["repository"],
            reference["number"],
            cwd,
            thread["branch"]
        ])
    } else if thread["branch"].is_null() {
        json!(["none", thread_id])
    } else if let Some(cwd) = cwd {
        json!(["branch", cwd, thread["branch"]])
    } else {
        json!(["missing-project", thread_id])
    };
    key.to_string()
}

/// `Map.groupBy(lookupCandidates, lookupKey)`.
fn group_by_lookup<'a>(
    threads: &[&'a Value],
    cwd_by_thread_id: &HashMap<&str, String>,
) -> Vec<Group<'a>> {
    let mut groups: Vec<Group<'a>> = Vec::new();
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    for thread in threads.iter().copied() {
        let key = lookup_key(thread, cwd_by_thread_id);
        match index_by_key.get(&key) {
            Some(index) => groups[*index].threads.push(thread),
            None => {
                index_by_key.insert(key.clone(), groups.len());
                groups.push(Group {
                    key,
                    threads: vec![thread],
                });
            }
        }
    }
    groups
}

impl Lookups<'_> {
    fn is_deferred(&self, thread: &Value) -> bool {
        self.deferred.contains(thread_id_of(thread))
    }

    async fn settle_group(&self, group: &Group<'_>) {
        let settled = caught(async {
            // A thread of a project whose folder is not a repository has no branch pull request.
            let lookup = match self.pull_request_for(group).await {
                Err(Failure::Encoded(error)) if is_not_a_repository(&error) => Lookup::Undecided,
                lookup => lookup?,
            };
            let Lookup::Decided(pull_request) = lookup else {
                self.settle_deferred(group).await;
                return Ok(());
            };
            let pull_request = pull_request.as_ref();
            for thread in &group.threads {
                let ignores_lookup = self.is_deferred(thread) && !is_open(pull_request);
                let pull_request = pull_request.filter(|_| !ignores_lookup);
                self.settlement.settle_thread(thread, pull_request).await;
            }
            Ok(())
        });
        if let Err(cause) = settled.await {
            let thread_ids: Vec<&str> = group.threads.iter().copied().map(thread_id_of).collect();
            tracing::warn!(?thread_ids, %cause, "automatic thread settlement skipped");
            self.settle_deferred(group).await;
        }
    }

    async fn settle_deferred(&self, group: &Group<'_>) {
        for thread in &group.threads {
            if self.is_deferred(thread) {
                self.settlement.settle_thread(thread, None).await;
            }
        }
    }

    fn owned_by_another_thread(&self, pull_request: Option<&Value>) -> bool {
        pull_request
            .filter(|pull_request| pull_request["state"] != "open")
            .and_then(|pull_request| branch_pull_request_key(self.settlement.hosts(), pull_request))
            .is_some_and(|key| self.explicitly_linked.contains(&key))
    }

    /// Whether `pullRequest` would settle a thread of `group` now.
    async fn would_settle(
        &self,
        group: &Group<'_>,
        pull_request: &SettlementPullRequest,
    ) -> Result<bool, Failure> {
        let services = &self.settlement.services;
        let settings = services.settings.get_settings().await?;
        let mut project_settings = ProjectSettings::new(&settings);
        let now_ms = services.clock.now();
        Ok(group.threads.iter().any(|thread| {
            let settings = project_settings.of(thread);
            resolve_auto_settlement_at(thread, Some(pull_request), now_ms, settings).is_some()
        }))
    }

    /// Forgets that a shell closed a pull request of these threads. Whether one had.
    fn take_shell_closed(&self, group: &Group<'_>) -> bool {
        let mut state = self.settlement.state();
        let mut was_closed = false;
        for thread in &group.threads {
            was_closed |= state.shell_closed_threads.remove(thread_id_of(thread));
        }
        was_closed
    }

    async fn pull_request_for(&self, group: &Group<'_>) -> Result<Lookup, Failure> {
        let Some(thread) = group.threads.first().copied() else {
            return Ok(Lookup::Undecided);
        };
        if let Some(reference) = reference_of(thread) {
            return self.referenced_pull_request(group, thread, reference).await;
        }
        let Some(branch) = text(thread, "branch") else {
            return Ok(Lookup::Decided(None));
        };
        let Some(cwd) = self.cwd_by_thread_id.get(thread_id_of(thread)) else {
            return Err(Failure::Defect("thread project not found".to_owned()));
        };
        self.branch_pull_request(group, cwd, branch).await
    }

    async fn referenced_pull_request(
        &self,
        group: &Group<'_>,
        thread: &Value,
        reference: &Value,
    ) -> Result<Lookup, Failure> {
        let hosts = self.settlement.hosts();
        if thread["linkedPullRequest"].is_null() {
            // The one link of such a thread has `legacyThreadPullRequestKey(reference)`.
            let links = thread_pull_requests_of(hosts, &json!({ "linkedPullRequest": reference }));
            let is_linked = links.iter().any(|link| {
                self.explicitly_linked.contains(&link_key_of(
                    hosts,
                    &json!({
                        "host": link["host"],
                        "repository": link["repository"],
                        "number": link["number"],
                    }),
                ))
            });
            if is_linked {
                return Ok(Lookup::Undecided);
            }
        }
        let services = &self.settlement.services;
        let project_id = text(reference, "projectId").unwrap_or_default();
        let repository = text(reference, "repository").unwrap_or_default();
        // Only matching PR links settle from this merge event; unrelated links require fresh lookup.
        let merge = self.merged_pull_request.filter(|merged| {
            project_id == merged.project_id
                && repository.to_lowercase() == merged.repository.to_lowercase()
                && reference["number"].as_u64() == Some(merged.number)
        });
        if merge.is_none() && !self.projects.contains_key(project_id) {
            return Err(Failure::Defect(
                "linked pull request project not found".to_owned(),
            ));
        }
        let read_key = quiet_read_key(reference);
        let shell_closed = self.take_shell_closed(group);
        if shell_closed {
            self.settlement.state().quiet_open_read_at.remove(&read_key);
        } else if merge.is_none()
            && self
                .settlement
                .state()
                .quiet_open_read_at
                .contains_key(&read_key)
        {
            return Ok(Lookup::Decided(Some(SettlementPullRequest {
                state: "open".to_owned(),
                closed_at: None,
                merged_at: None,
            })));
        }
        let terminal = match merge {
            Some(merged) => SettlementPullRequest {
                state: "merged".to_owned(),
                closed_at: None,
                merged_at: Some(merged.merged_at.clone()),
            },
            None => {
                let summary = services
                    .pull_requests
                    .summary(
                        json!({
                            "projectId": project_id,
                            "repository": repository,
                            "number": reference["number"],
                        }),
                        SummaryOptions {
                            recover_transient_failure: false,
                            bypass_cache: shell_closed,
                        },
                    )
                    .await?;
                let updated_at_ms = to_millis(&summary, "updatedAt");
                if summary["state"] == "open"
                    && updated_at_ms.is_some_and(|at_ms| self.now_ms - at_ms >= QUIET_AFTER_MS)
                {
                    self.settlement.record_quiet_read(read_key, self.now_ms);
                }
                SettlementPullRequest::from(&summary)
            }
        };
        let cwd = self.cwd_by_thread_id.get(thread_id_of(thread));
        if let (true, Some(branch), Some(cwd)) =
            (terminal.state != "open", text(thread, "branch"), cwd)
        {
            if !self.would_settle(group, &terminal).await? {
                return Ok(Lookup::Undecided);
            }
            let options = BranchPullRequestOptions {
                refresh: true,
                fresh_git_state: false,
                confirm_terminal: true,
            };
            let current = services
                .git
                .branch_pull_request(cwd, branch, options)
                .await?;
            let project = text(thread, "projectId").and_then(|id| self.projects.get(id));
            if let (Some(current), Some(project)) = (current, project)
                && current["state"] == "open"
                && pull_request_matches_project(hosts, &current, project)
            {
                return Ok(Lookup::Decided(Some(SettlementPullRequest::from(&current))));
            }
        }
        Ok(Lookup::Decided(Some(terminal)))
    }

    async fn branch_pull_request(
        &self,
        group: &Group<'_>,
        cwd: &str,
        branch: &str,
    ) -> Result<Lookup, Failure> {
        let git = &self.settlement.services.git;
        let refresh = self.take_shell_closed(group);
        let has_deferred = group.threads.iter().any(|thread| self.is_deferred(thread));
        let is_scheduled = self
            .scheduled
            .as_ref()
            .is_none_or(|scheduled| scheduled.contains(&group.key));
        if !refresh && !has_deferred && !is_scheduled {
            return Ok(Lookup::Undecided);
        }
        // Remembered git state is enough to rule a thread out; only an answer
        // that would settle it is confirmed against fresh git state.
        let options = BranchPullRequestOptions {
            refresh,
            fresh_git_state: false,
            confirm_terminal: false,
        };
        let remembered = git.branch_pull_request(cwd, branch, options).await?;
        self.settlement.state().no_pull_request_rechecks.record(
            &group.key,
            self.now_ms as f64,
            remembered.is_some(),
        );
        let is_owned = self.owned_by_another_thread(remembered.as_ref());
        let decided = |pull_request: Option<&Value>| {
            Lookup::Decided(pull_request.map(SettlementPullRequest::from))
        };
        let terminal = remembered
            .as_ref()
            .filter(|pull_request| !refresh && pull_request["state"] != "open");
        let Some(terminal) = terminal else {
            return Ok(if is_owned {
                Lookup::Undecided
            } else {
                decided(remembered.as_ref())
            });
        };
        // A deferred thread confirms first: a reused branch can have a new open PR.
        if !has_deferred
            && (is_owned
                || !self
                    .would_settle(group, &SettlementPullRequest::from(terminal))
                    .await?)
        {
            return Ok(Lookup::Undecided);
        }
        let options = BranchPullRequestOptions {
            refresh: false,
            fresh_git_state: true,
            confirm_terminal: true,
        };
        let fresh = git.branch_pull_request(cwd, branch, options).await?;
        Ok(if self.owned_by_another_thread(fresh.as_ref()) {
            Lookup::Undecided
        } else {
            decided(fresh.as_ref())
        })
    }
}

fn is_not_a_repository(error: &Value) -> bool {
    error["_tag"] == "GitCommandError" && error["reason"] == "not_a_repository"
}
