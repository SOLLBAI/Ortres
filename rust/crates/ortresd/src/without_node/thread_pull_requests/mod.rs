//! Finds the pull request of a thread's branch, and those of the tracked repositories that a thread
//! changed: `ThreadPullRequestServiceV2` of Node
//! (`apps/server/src/orchestration-v2/ThreadPullRequestService.ts`). Its third part, the revisions
//! of linked threads, is `linked_thread_changes.rs`.

mod host;
mod queue;

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use indexmap::{IndexMap, IndexSet};
use ortres_orchestration::no_pull_request_rechecks::{BranchActivity, NoPullRequestRechecks};
use ortres_shared::date_parse::date_parse;
use ortres_store::payload_scalars::iso_millis;
use serde_json::{Value, json};

use self::host::Live;
use self::queue::{Request, Requests};
use crate::background::background_policy::ShouldRunOpportunisticWork;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::orchestrator_runtime::run::RunningThreads;
use crate::pull_request::pull_request_service::filter_options_limit::selector_identity;
use crate::pull_request::pull_request_service::live::background::BackgroundPullRequests;
use crate::server_source_control_provider::RepositoryIdentity;
use crate::source_control::thread_pull_requests::ThreadPullRequests;
use crate::vcs_branch::VcsState;
use crate::watch_directory_replacements::AbortOnDrop;

const BACKFILL_ATTEMPTS: u32 = 5;
const BACKFILL_THREADS: usize = 64;
const SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const REPOSITORY_LOOKUPS: usize = 4;
/// Branch lookups that run together share one request to GitHub.
const GROUPS: usize = 32;

/// An error is its text, for the log.
type Answer<T> = Result<T, String>;

/// The options of `GitManager.branchPullRequest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BranchOptions {
    refresh: bool,
    fresh_git_state: bool,
    /// `true` when TypeScript leaves it out.
    confirm_terminal: bool,
}

impl BranchOptions {
    fn found(refresh: bool) -> Self {
        Self {
            refresh,
            fresh_git_state: false,
            confirm_terminal: false,
        }
    }

    const CONFIRMED: Self = Self {
        refresh: false,
        fresh_git_state: true,
        confirm_terminal: true,
    };
}

/// A checkout that a thread worked in, of the repository at `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChangedRepository {
    path: String,
    cwd: String,
}

trait Host: Send + Sync {
    fn now_ms(&self) -> i64;
    fn uuid(&self) -> String;
    /// `getPullRequestSnapshot`.
    fn snapshot<'a>(
        &'a self,
        thread_id: Option<&'a str>,
        unsettled_only: bool,
    ) -> BoxFuture<'a, Answer<Value>>;
    fn changed_repositories<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Answer<Vec<ChangedRepository>>>;
    fn projects(&self) -> BoxFuture<'_, Answer<Vec<Value>>>;
    fn project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Answer<Option<Value>>>;
    fn identity<'a>(
        &'a self,
        workspace_root: &'a str,
        refresh: bool,
    ) -> BoxFuture<'a, Option<RepositoryIdentity>>;
    /// Also when that cannot be told, so that one unreadable folder does not move its lookup.
    fn has_git<'a>(&'a self, worktree: &'a str) -> BoxFuture<'a, bool>;
    fn local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Answer<Value>>;
    fn branch_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
        options: BranchOptions,
    ) -> BoxFuture<'a, Answer<Option<Value>>>;
    /// The address of the pull request that this app checked out onto the branch.
    fn checked_out_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
    ) -> BoxFuture<'a, Option<String>>;
    /// `PullRequestService.summary` without the recovery of a failure.
    fn summary<'a>(&'a self, reference: &'a Value) -> BoxFuture<'a, Answer<Value>>;
    fn dispatch(&self, command: Value) -> BoxFuture<'_, Answer<()>>;
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

fn id_of(value: &Value) -> &str {
    value["id"].as_str().unwrap_or_default()
}

fn millis(time: &Value) -> i64 {
    time.as_str().and_then(iso_millis).unwrap_or_default()
}

fn is_settled(thread: &Value) -> bool {
    thread["settledOverride"] == "settled" || !thread["settledAt"].is_null()
}

/// `samePullRequest`; null is none.
fn is_same(left: &Value, right: &Value) -> bool {
    if left.is_null() || right.is_null() {
        return left.is_null() && right.is_null();
    }
    let repository = |link: &Value| link["repository"].as_str().map(str::to_lowercase);
    left["projectId"] == right["projectId"]
        && repository(left) == repository(right)
        && left["number"].as_u64() == right["number"].as_u64()
        && left["url"] == right["url"]
}

/// `pullRequestPredatesThread`.
fn predates(pull_request: &Value, thread: &Value) -> bool {
    let ended_at = match pull_request["state"].as_str() {
        Some("merged") => &pull_request["mergedAt"],
        Some("closed") => &pull_request["closedAt"],
        _ => return false,
    };
    let ended_at = ended_at.as_str().and_then(date_parse);
    ended_at.is_some_and(|ended_at| ended_at < millis(&thread["createdAt"]))
}

fn is_over(pull_request: &Value) -> bool {
    matches!(pull_request["state"].as_str(), Some("merged" | "closed"))
}

/// Threads that share one lookup: the project, folder and branch are the same.
struct Group<'a> {
    cwd: Option<String>,
    threads: Vec<&'a Value>,
}

struct Lookup<'a> {
    key: &'a str,
    group: &'a Group<'a>,
    project: &'a Value,
    /// Of the snapshot that the threads are from.
    sequence: &'a Value,
    now_ms: i64,
    refresh: bool,
}

/// What a lookup changes about a thread. The pull requests are null for none.
struct Plan<'a> {
    thread: &'a Value,
    branch_pull_request: Value,
    replacement: Option<Value>,
}

struct Service<H> {
    host: H,
    definitions: Arc<SourceControlDefinitionRegistry>,
    links: ThreadPullRequests,
    requests: Requests,
    /// Settled threads that are still to be looked up once, with the attempts left.
    backfill: Mutex<IndexMap<String, u32>>,
    rechecks: Mutex<NoPullRequestRechecks>,
}

impl<H: Host> Service<H> {
    fn new(host: H, definitions: Arc<SourceControlDefinitionRegistry>) -> Self {
        Self {
            host,
            links: ThreadPullRequests::over(Arc::clone(&definitions)),
            definitions,
            requests: Requests::default(),
            backfill: Mutex::default(),
            rechecks: Mutex::default(),
        }
    }

    fn backfill(&self) -> MutexGuard<'_, IndexMap<String, u32>> {
        self.backfill.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn rechecks(&self) -> MutexGuard<'_, NoPullRequestRechecks> {
        self.rechecks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn finish(&self, threads: &[&Value]) {
        let mut backfill = self.backfill();
        for thread in threads {
            backfill.shift_remove(id_of(thread));
        }
    }

    fn fail(&self, threads: &[&Value]) {
        let mut backfill = self.backfill();
        for thread in threads {
            match backfill.get_mut(id_of(thread)) {
                Some(1) => {
                    backfill.shift_remove(id_of(thread));
                }
                Some(left) => *left -= 1,
                None => {}
            }
        }
    }

    fn is_of(&self, pull_request: &Value, identity: Option<&RepositoryIdentity>) -> bool {
        let canonical = |key: &str| self.definitions.canonical_repository_key(key);
        let (Some(key), Some(identity)) = (pull_request["repositoryKey"].as_str(), identity) else {
            return false;
        };
        canonical(key) == canonical(&identity.canonical_key)
    }

    /// Takes up the settled threads of a start that have no pull request yet.
    fn start_backfill(&self, threads: &[&Value]) {
        let mut candidates: Vec<&Value> = (threads.iter().copied())
            .filter(|thread| {
                thread["archivedAt"].is_null()
                    && !thread["branch"].is_null()
                    && is_settled(thread)
                    && thread["branchPullRequest"].is_null()
            })
            .collect();
        // Nothing records that a branch has none, so each start repeats this for the latest.
        candidates.sort_by_key(|thread| Reverse(millis(&thread["updatedAt"])));
        let mut backfill = self.backfill();
        for thread in candidates.into_iter().take(BACKFILL_THREADS) {
            backfill.insert(id_of(thread).to_owned(), BACKFILL_ATTEMPTS);
        }
    }

    async fn synchronize(&self, request: &Request) -> Answer<()> {
        let (thread_id, refresh, is_backfill) = match request {
            Request::Sweep { backfill } => (None, false, *backfill),
            Request::Thread { id, refresh } => (Some(id.as_str()), *refresh, false),
        };
        let unsettled_only = thread_id.is_none() && !is_backfill && self.backfill().is_empty();
        let (snapshot, projects) = futures::try_join!(
            self.host.snapshot(thread_id, unsettled_only),
            self.host.projects(),
        )?;
        // A child refreshes after its own runs.
        let in_snapshot: Vec<&Value> = (list(&snapshot, "threads").iter())
            .filter(|thread| {
                thread_id.is_some() || thread["lineage"]["relationshipToParent"] != "subagent"
            })
            .collect();
        let projects: HashMap<&str, &Value> = projects
            .iter()
            .map(|project| (id_of(project), project))
            .collect();
        let now_ms = self.host.now_ms();
        if is_backfill {
            self.start_backfill(&in_snapshot);
        }
        let with_branch: HashSet<&str> = (in_snapshot.iter())
            .filter(|thread| !thread["branch"].is_null())
            .map(|thread| id_of(thread))
            .collect();
        self.backfill().retain(|id, _| {
            with_branch.contains(id.as_str()) || thread_id.is_some_and(|asked| asked != id)
        });
        let threads: Vec<&Value> = {
            let backfill = self.backfill();
            let is_wanted = |thread: &&Value| {
                thread["archivedAt"].is_null()
                    && (!is_settled(thread)
                        || thread_id.is_some()
                        || backfill.contains_key(id_of(thread)))
                    && !(thread["branch"].is_null() && thread["branchPullRequest"].is_null())
            };
            in_snapshot.iter().copied().filter(is_wanted).collect()
        };
        let groups = self.group(threads, &projects).await;
        let waiting = if thread_id.is_none() {
            self.not_due(&groups, now_ms)
        } else {
            HashSet::new()
        };

        let mut lookups = Vec::new();
        for (key, group) in &groups {
            let Some(project) = projects.get(project_of(group.threads[0])) else {
                self.finish(&group.threads);
                continue;
            };
            if !waiting.contains(key) {
                let lookup = Lookup {
                    key,
                    group,
                    project,
                    sequence: &snapshot["snapshotSequence"],
                    now_ms,
                    refresh,
                };
                lookups.push(self.try_look_up(lookup).boxed());
            }
        }
        together(GROUPS, lookups).await;

        let Some(thread_id) = thread_id else {
            self.rechecks().retain(|key| groups.contains_key(key));
            return Ok(());
        };
        let asked = in_snapshot.iter().find(|thread| id_of(thread) == thread_id);
        if let Some(thread) = asked
            && let Some(project) = projects.get(project_of(thread))
            && let Err(error) = self.link_repositories(thread, project, refresh).await
        {
            tracing::warn!(error, thread_id, "repository pull request discovery failed");
        }
        Ok(())
    }

    /// Threads whose worktree is gone share the lookup of the project's folder. A worktree can
    /// outlive its `.git`, and Git there is in no repository.
    async fn group<'a>(
        &self,
        threads: Vec<&'a Value>,
        projects: &HashMap<&str, &Value>,
    ) -> IndexMap<String, Group<'a>> {
        let mut folders = Vec::new();
        for thread in &threads {
            let project = projects.get(project_of(thread)).copied();
            folders.push(self.folder_of(thread, project).boxed());
        }
        let folders = together(GROUPS, folders).await;
        let mut groups: IndexMap<String, Group<'a>> = IndexMap::new();
        for (thread, cwd) in threads.into_iter().zip(folders) {
            let key = json!([thread["projectId"], cwd, thread["branch"]]).to_string();
            let group = groups.entry(key).or_insert_with(|| Group {
                cwd,
                threads: Vec::new(),
            });
            group.threads.push(thread);
        }
        groups
    }

    async fn folder_of(&self, thread: &Value, project: Option<&Value>) -> Option<String> {
        if let Some(worktree) = thread["worktreePath"].as_str()
            && self.host.has_git(worktree).await
        {
            return Some(worktree.to_owned());
        }
        project?["workspaceRoot"].as_str().map(str::to_owned)
    }

    /// The branches without a pull request that a sweep leaves out this time.
    fn not_due(&self, groups: &IndexMap<String, Group<'_>>, now_ms: i64) -> HashSet<String> {
        let branches: Vec<BranchActivity> = {
            let backfill = self.backfill();
            (groups.iter())
                .filter(|(_, group)| {
                    !group.threads[0]["branch"].is_null()
                        && group.threads.iter().all(|thread| {
                            thread["branchPullRequest"].is_null()
                                && !backfill.contains_key(id_of(thread))
                        })
                })
                .map(|(key, group)| {
                    let active = group
                        .threads
                        .iter()
                        .map(|thread| millis(&thread["updatedAt"]));
                    BranchActivity {
                        key: key.clone(),
                        activity_at_ms: active.max().unwrap_or_default() as f64,
                    }
                })
                .collect()
        };
        let due = self.rechecks().select(now_ms as f64, &branches);
        (branches.into_iter())
            .map(|branch| branch.key)
            .filter(|key| !due.contains(key))
            .collect()
    }

    async fn try_look_up(&self, lookup: Lookup<'_>) {
        let threads = &lookup.group.threads;
        if let Err(error) = self.look_up(&lookup).await {
            let ids: Vec<&str> = threads.iter().map(|thread| id_of(thread)).collect();
            tracing::warn!(error, threads = ?ids, "thread branch pull request lookup failed");
            self.fail(threads);
        }
    }

    async fn look_up(&self, lookup: &Lookup<'_>) -> Answer<()> {
        let &Lookup {
            key,
            group,
            project,
            sequence,
            now_ms,
            refresh,
        } = lookup;
        let threads = &group.threads;
        let branch = threads[0]["branch"].as_str();
        let root = project["workspaceRoot"].as_str().unwrap_or_default();
        // After a turn read afresh, because an agent can add a remote.
        let identity = self.host.identity(root, refresh).await;
        let selector = identity.as_ref().map(selector_identity);
        let repository = self.definitions.repository_selector(selector.as_ref());
        if branch.is_some() && repository.is_none() {
            self.finish(threads);
            return Ok(());
        }
        let cwd = group.cwd.as_deref().unwrap_or(root);
        let mut detected = None;
        if let Some(branch) = branch {
            let options = BranchOptions::found(refresh);
            detected = self.host.branch_pull_request(cwd, branch, options).await?;
            let found = detected.is_some();
            self.rechecks().record(key, now_ms as f64, found);
        }
        if let Some(detected) = &detected
            && !self.is_of(detected, identity.as_ref())
        {
            self.finish(threads);
            return Ok(());
        }
        let reference = match (&detected, &repository) {
            (Some(detected), Some(repository)) => json!({
                "projectId": project["id"],
                "repository": repository,
                "number": detected["number"],
                "url": detected["url"],
            }),
            _ => Value::Null,
        };

        // Only a new link is refused: a thread keeps one that it has, and a pull request that the
        // user checked out stays with the threads made for it, however long ago it ended.
        let is_older = |thread: &Value| {
            let detected = detected.as_ref();
            detected.is_some_and(|detected| predates(detected, thread))
                && !is_same(&thread["branchPullRequest"], &reference)
        };
        let mut drops_older = false;
        if let (Some(detected), Some(branch)) = (&detected, branch)
            && threads.iter().any(|thread| is_older(thread))
        {
            let checked_out = self.host.checked_out_pull_request(cwd, branch).await;
            drops_older = checked_out.as_deref() != detected["url"].as_str();
        }

        let mut plans = Vec::new();
        for &thread in threads {
            let found = if drops_older && is_older(thread) {
                &Value::Null
            } else {
                &reference
            };
            match self
                .plan(thread, found, detected.as_ref(), &reference)
                .await
            {
                Ok(Some(plan)) => plans.push(plan),
                Ok(None) => self.finish(&[thread]),
                Err(error) => {
                    let thread_id = id_of(thread);
                    tracing::warn!(error, thread_id, "thread pull request discovery failed");
                    self.fail(&[thread]);
                }
            }
        }
        if plans.is_empty() {
            return Ok(());
        }
        if let (Some(detected), Some(branch)) = (&detected, branch)
            && !self.is_still_there(detected, cwd, branch, root).await?
        {
            let threads: Vec<&Value> = plans.iter().map(|plan| plan.thread).collect();
            self.fail(&threads);
            return Ok(());
        }
        for plan in plans {
            match self.save(&plan, project, sequence).await {
                Ok(true) => self.finish(&[plan.thread]),
                Ok(false) => self.fail(&[plan.thread]),
                Err(error) => {
                    let thread_id = id_of(plan.thread);
                    tracing::warn!(error, thread_id, "thread pull request update failed");
                    self.fail(&[plan.thread]);
                }
            }
        }
        Ok(())
    }

    /// `None` when nothing changes. `found` is what the lookup means for this thread.
    async fn plan<'a>(
        &self,
        thread: &'a Value,
        found: &Value,
        detected: Option<&Value>,
        reference: &Value,
    ) -> Answer<Option<Plan<'a>>> {
        let saved = &thread["branchPullRequest"];
        let mut branch_pull_request = found.clone();
        // The project's folder can be on another branch by now. What ended there stays.
        if found.is_null()
            && !thread["branch"].is_null()
            && thread["worktreePath"].is_null()
            && !saved.is_null()
        {
            let previous = self.host.summary(saved).await?;
            if previous["headBranch"] == thread["branch"] && is_over(&previous) {
                branch_pull_request = saved.clone();
            }
        }
        let linked = &thread["linkedPullRequest"];
        let mut replacement = None;
        if list(thread, "pullRequests").is_empty()
            && !linked.is_null()
            && detected.is_some_and(|detected| detected["state"] == "open")
            && !reference.is_null()
            && !is_same(linked, reference)
            && is_over(&self.host.summary(linked).await?)
        {
            replacement = Some(reference.clone());
        }
        if is_same(saved, &branch_pull_request) && replacement.is_none() {
            return Ok(None);
        }
        Ok(Some(Plan {
            thread,
            branch_pull_request,
            replacement,
        }))
    }

    /// Asks Git and the remotes once more before anything is saved.
    async fn is_still_there(
        &self,
        detected: &Value,
        cwd: &str,
        branch: &str,
        root: &str,
    ) -> Answer<bool> {
        let options = BranchOptions::CONFIRMED;
        let current = self.host.branch_pull_request(cwd, branch, options).await?;
        let identity = self.host.identity(root, true).await;
        Ok(current.is_some_and(|current| {
            ["number", "url", "state", "repositoryKey"]
                .iter()
                .all(|key| current[key] == detected[key])
                && self.is_of(&current, identity.as_ref())
        }))
    }

    /// Whether the project still is where it was looked up.
    async fn save(&self, plan: &Plan<'_>, project: &Value, sequence: &Value) -> Answer<bool> {
        let (thread, project_id) = (plan.thread, id_of(project));
        let current = self.host.project(project_id).await?;
        let root = &project["workspaceRoot"];
        if current.is_none_or(|current| current["workspaceRoot"] != *root) {
            return Ok(false);
        }
        let id = id_of(thread);
        let mut command = json!({
            "type": "thread.pull-request.sync",
            "commandId": format!("server:thread-pull-request:{id}:{}", self.host.uuid()),
            "threadId": id,
            "projectId": project_id,
            "snapshotSequence": sequence,
            "expected": {
                "workspaceRoot": root,
                "branch": thread["branch"],
                "worktreePath": thread["worktreePath"],
                "linkedPullRequest": thread["linkedPullRequest"],
                "branchPullRequest": thread["branchPullRequest"],
            },
            "branchPullRequest": plan.branch_pull_request,
        });
        if let Some(replacement) = &plan.replacement {
            command["linkedPullRequest"] = replacement.clone();
        }
        self.host.dispatch(command).await?;
        Ok(true)
    }

    /// Each tracked repository that a thread changed has a branch of its own. Only a thread's own
    /// events ask: a sweep would ask the host about every repository of every thread each minute.
    async fn link_repositories(
        &self,
        thread: &Value,
        project: &Value,
        refresh: bool,
    ) -> Answer<()> {
        let tracked = list(project, "trackedFolders");
        if tracked.is_empty() || !thread["archivedAt"].is_null() {
            return Ok(());
        }
        let changed = self.host.changed_repositories(id_of(thread)).await?;
        let folders: IndexSet<String> = (changed.into_iter())
            .filter(|changed| tracked.iter().any(|folder| folder["path"] == *changed.path))
            .map(|changed| changed.cwd)
            .collect();
        let mut lookups = Vec::new();
        for cwd in &folders {
            lookups.push(self.try_link_repository(thread, cwd, refresh).boxed());
        }
        together(REPOSITORY_LOOKUPS, lookups).await;
        Ok(())
    }

    async fn try_link_repository(&self, thread: &Value, cwd: &str, refresh: bool) {
        if let Err(error) = self.link_repository(thread, cwd, refresh).await {
            let thread_id = id_of(thread);
            tracing::warn!(
                error,
                thread_id,
                cwd,
                "repository pull request lookup failed"
            );
        }
    }

    async fn link_repository(&self, thread: &Value, cwd: &str, refresh: bool) -> Answer<()> {
        let local = self.host.local_status(cwd).await?;
        let Some(branch) = local["refName"].as_str() else {
            return Ok(());
        };
        if local["isRepo"] != true || local["isDefaultRef"] == true {
            return Ok(());
        }
        // The repositories of a worktree thread are on its branch. A checkout recorded before the
        // thread moved is the shared one, whose branch is of someone else.
        if !thread["worktreePath"].is_null() && thread["branch"] != branch {
            return Ok(());
        }
        let options = BranchOptions::found(refresh);
        let detected = self.host.branch_pull_request(cwd, branch, options).await?;
        let Some(detected) = detected.filter(|detected| detected["state"] == "open") else {
            return Ok(());
        };
        let url = detected["url"].as_str().unwrap_or_default();
        let Some(parsed) = self.definitions.parse_change_request_url(url) else {
            return Ok(());
        };
        let id = id_of(thread);
        let link = json!({
            "type": "thread.pull-request.link",
            "commandId":
                format!("server:thread-repository-pull-request:{id}:{}", self.host.uuid()),
            "threadId": id,
            "host": parsed.link.host,
            "repository": parsed.link.repository,
            "number": parsed.link.number,
            "url": url,
            "source": "created",
        });
        // One that the user removed from a stack stays as a hidden link and is not added again.
        let is_new = !(self.links.thread_pull_requests_of(thread).iter()).any(|known| {
            (self.links).thread_pull_request_keys_equal(&known.into(), &(&link).into())
        });
        if is_new {
            self.host.dispatch(link).await?;
        }
        Ok(())
    }

    /// `refreshForEvent`.
    fn hear(&self, event: &Value) {
        let refresh = match event["type"].as_str() {
            Some("thread.created" | "thread.unarchived" | "thread.metadata-updated") => false,
            Some("thread.unsettled" | "checkpoint.captured") => true,
            Some("run.updated")
                if matches!(
                    event["payload"]["status"].as_str(),
                    Some("completed" | "failed" | "cancelled" | "interrupted")
                ) =>
            {
                true
            }
            _ => return,
        };
        if let Some(thread_id) = event["threadId"].as_str() {
            self.requests.thread(thread_id, refresh);
        }
    }

    async fn sweep(&self, may_sweep: ShouldRunOpportunisticWork) {
        self.requests.sweep(true);
        self.requests.drained().await;
        loop {
            tokio::time::sleep(SWEEP_INTERVAL).await;
            // It only finds what was opened outside a turn, which nobody sees without a client.
            if may_sweep().await {
                self.requests.sweep(false);
                self.requests.drained().await;
            }
        }
    }

    /// Never ends.
    async fn run(&self, events: BoxStream<'static, Value>, may_sweep: ShouldRunOpportunisticWork) {
        let hearing = events.for_each(|event| {
            self.hear(&event);
            std::future::ready(())
        });
        let working = async {
            loop {
                let request = self.requests.next().await;
                if let Err(error) = self.synchronize(&request).await {
                    tracing::warn!(error, "thread pull request refresh failed");
                }
                self.requests.done();
            }
        };
        tokio::join!(hearing, working, self.sweep(may_sweep));
    }
}

/// What `works` come to, in their order, with at most `limit` of them at once.
async fn together<T>(limit: usize, works: Vec<BoxFuture<'_, T>>) -> Vec<T> {
    stream::iter(works).buffered(limit).collect().await
}

fn project_of(thread: &Value) -> &str {
    thread["projectId"].as_str().unwrap_or_default()
}

/// Looks for the pull requests of `threads` for as long as what it returns lives.
pub fn follow(
    threads: Arc<RunningThreads>,
    vcs: Arc<VcsState>,
    may_sweep: ShouldRunOpportunisticWork,
) -> AbortOnDrop {
    let events = threads.runtime.orchestrator.stream_domain_events();
    let events = events.filter_map(|event| async move {
        event
            .inspect_err(|error| tracing::warn!(%error, "the threads are not followed"))
            .ok()
    });
    let definitions = Arc::clone(&threads.source_control().definitions);
    let live = Live {
        pull_requests: BackgroundPullRequests(Arc::clone(threads.pull_requests())),
        threads,
        vcs,
    };
    let service = Service::new(live, definitions);
    AbortOnDrop(tokio::spawn(async move {
        service.run(events.boxed(), may_sweep).await;
    }))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
