//! `readRemoteStatus` of `GitManager.ts` from its details on: the branch's pull request, looked up
//! at the host at most once a minute, and the counts that a merged one settles.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use indexmap::IndexMap;
use ortres_shared::keyed_lock::{self, KeyedLock};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::time::Instant;

use super::pull_request_lookup::{Asked, Head, Lookup, RepositoryKeys, state_of};
use super::{Answer, Server, text};
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::git_run_stacked_action::StepError;
use crate::git_stacked_pull_request::PullRequests;
use crate::git_worktree_base_run::resolve_default_branch_name;
use crate::project::project_service::blocking;
use crate::server_source_control_provider::ChangeRequest;
use crate::source_control::thread_pull_requests::{ThreadPullRequestKeySource, ThreadPullRequests};
use ortres_forge::server_pull_request_utils::to_iso_utc;

const OPEN_TTL: Duration = Duration::from_secs(60);
const NO_OPEN_TTL: Duration = Duration::from_secs(5 * 60);
const FIRST_FAILURE_TTL: Duration = Duration::from_secs(20);
const MAX_FAILURE_TTL: Duration = Duration::from_secs(15 * 60);
/// `PR_LOOKUP_GIT_STATE_TTL`.
const GIT_STATE_TTL: Duration = Duration::from_secs(5 * 60);
const CAPACITY: usize = 2048;
/// What a follower that falls behind still gets.
const CHANGES: usize = 64;

/// Everything a lookup depends on. The epoch is counted up to forget what was found.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    cwd: String,
    asked: Asked,
    epoch: u64,
}

type Looked = Result<Arc<Lookup>, StepError>;

#[derive(Clone)]
struct Kept {
    until: Instant,
    found: Looked,
}

/// Which answers that are still kept a lookup does not take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    Nothing,
    /// That there is no pull request.
    Missing,
    /// Whatever was found. A failure stays, so that a host in trouble is not asked at once.
    Found,
}

/// The last answer for a branch, for when the host does not answer.
#[derive(Clone)]
struct LastKnown {
    pr: Option<Value>,
    head_sha: Option<String>,
    upstream_ref: Option<String>,
    head_branch: String,
    remote_name: Option<String>,
    keys: RepositoryKeys,
}

impl LastKnown {
    /// `resolveLastKnownPr`: whether it is still about the same branch of the same repository.
    fn is_of(&self, upstream_ref: Option<&str>, head: &Head) -> bool {
        if self.head_branch != head.context.head_branch {
            return false;
        }
        // A key that could not be read says nothing.
        if let (Some(known), Some(current)) = (&self.keys.head, &head.keys.head) {
            return known == current;
        }
        if self.upstream_ref.is_some()
            && upstream_ref.is_some()
            && let (Some(known), Some(current)) = (&self.remote_name, &head.context.remote_name)
        {
            return known == current;
        }
        true
    }
}

/// What Git said of a branch, which every sweep would read again otherwise.
#[derive(Clone)]
pub struct GitState {
    read_at: Instant,
    /// `None` without any remote.
    pub asked: Option<Asked>,
    /// The repositories behind `remote`.
    pub keys: Option<(Option<String>, RepositoryKeys)>,
}

impl GitState {
    pub fn of(asked: Option<Asked>) -> Self {
        Self {
            read_at: Instant::now(),
            asked,
            keys: None,
        }
    }
}

#[derive(Default)]
struct State {
    /// `prLookupGitStateByKey`, by folder and branch.
    git: IndexMap<(String, String), GitState>,
    epochs: IndexMap<String, u64>,
    kept: IndexMap<Key, Kept>,
    failures: IndexMap<Key, u32>,
    /// By folder and branch: another upstream must not lose it.
    last_known: IndexMap<(String, String), LastKnown>,
    /// State and whether it is a draft, by pull request (`lookupStates`).
    states: IndexMap<String, (String, bool)>,
}

pub struct PullRequestStatuses {
    state: Mutex<State>,
    lookups: KeyedLock<Key>,
    state_changes: broadcast::Sender<Value>,
}

impl Default for PullRequestStatuses {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            lookups: keyed_lock::make(),
            state_changes: broadcast::Sender::new(CHANGES),
        }
    }
}

fn put<K: std::hash::Hash + Eq, V>(entries: &mut IndexMap<K, V>, key: K, value: V) {
    entries.insert(key, value);
    if entries.len() > CAPACITY {
        entries.shift_remove_index(0);
    }
}

fn failure_ttl(failures: u32) -> Duration {
    let doubled = 2u32.saturating_pow(failures.saturating_sub(1));
    FIRST_FAILURE_TTL
        .saturating_mul(doubled)
        .min(MAX_FAILURE_TTL)
}

/// `normalizeStatusCacheKey`.
pub async fn real_path(cwd: &str) -> String {
    let cwd = cwd.to_owned();
    blocking(move || ortres_fs::read_file::node_realpath(&cwd).unwrap_or(cwd)).await
}

/// `toStatusPr`.
pub fn status_pr(pr: &ChangeRequest) -> Value {
    let mut shown = json!({
        "number": pr.number,
        "title": pr.title,
        "url": pr.url,
        "baseRef": pr.base_ref_name,
        "headRef": pr.head_ref_name,
        "state": state_of(pr),
    });
    if pr.is_draft == Some(true) {
        shown["isDraft"] = json!(true);
    }
    shown["updatedAt"] = json!(pr.updated_at.as_deref().map(to_iso_utc));
    shown
}

impl PullRequestStatuses {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `invalidateStatus`: the next status of `cwd` asks the host again.
    pub async fn forget(&self, cwd: &str) {
        let cwd = real_path(cwd).await;
        let mut state = self.state();
        state.git.retain(|(of, _), _| *of != cwd);
        *state.epochs.entry(cwd).or_default() += 1;
    }

    /// Counted up by [`Self::forget`].
    pub fn epoch(&self, cwd: &str) -> u64 {
        self.state().epochs.get(cwd).copied().unwrap_or(0)
    }

    /// What Git said of the branch in the last minutes.
    pub fn git_state(&self, cwd: &str, branch: &str) -> Option<GitState> {
        let state = self.state();
        let known = state.git.get(&(cwd.to_owned(), branch.to_owned()))?;
        (known.read_at.elapsed() < GIT_STATE_TTL).then(|| known.clone())
    }

    /// `epoch` is that of before Git was read. What was read before a [`Self::forget`], or before
    /// what is known by now, does not count.
    pub fn keep_git_state(&self, cwd: &str, branch: &str, epoch: u64, read: GitState) {
        let mut state = self.state();
        let key = (cwd.to_owned(), branch.to_owned());
        let is_older = (state.git.get(&key)).is_some_and(|known| known.read_at > read.read_at);
        if is_older || state.epochs.get(cwd).copied().unwrap_or(0) != epoch {
            return;
        }
        state.git.shift_remove(&key);
        put(&mut state.git, key, read);
    }

    /// The pull requests whose state a lookup found changed, from now on.
    pub fn state_changes(&self) -> broadcast::Receiver<Value> {
        self.state_changes.subscribe()
    }

    /// `noteLookupState`: one never seen before counts as open until now.
    fn note_state(&self, definitions: &Arc<SourceControlDefinitionRegistry>, pr: &ChangeRequest) {
        let parsed = definitions.parse_change_request_url(&pr.url);
        let Some(link) = parsed.map(|parsed| parsed.link) else {
            return;
        };
        if link.number != pr.number {
            return;
        }
        let key = ThreadPullRequests::over(Arc::clone(definitions))
            .normalize_thread_pull_request_key(&ThreadPullRequestKeySource {
                host: link.host,
                repository: link.repository,
                number: link.number,
                authority: link.authority,
                url: None,
            });
        let id = format!("{}/{}#{}", key.host, key.repository, key.number);
        let now = (state_of(pr).to_owned(), pr.is_draft == Some(true));
        let mut state = self.state();
        let before = state.states.shift_remove(&id);
        put(&mut state.states, id, now.clone());
        drop(state);
        if before.unwrap_or_else(|| ("open".to_owned(), false)) != now {
            // Nobody may follow.
            let _ = self.state_changes.send(json!({
                "host": key.host,
                "repository": key.repository,
                "number": key.number,
            }));
        }
    }

    fn kept(&self, key: &Key) -> Option<Looked> {
        let state = self.state();
        let kept = state.kept.get(key)?;
        (Instant::now() < kept.until).then(|| kept.found.clone())
    }

    fn keep(&self, key: &Key, found: &Looked) {
        let mut state = self.state();
        let ttl = match found {
            Ok(lookup) => {
                state.failures.shift_remove(key);
                let latest = lookup.latest.as_ref();
                if latest.is_some_and(|pr| state_of(pr) == "open") {
                    OPEN_TTL
                } else {
                    NO_OPEN_TTL
                }
            }
            Err(_) => {
                let failures = state.failures.get(key).map_or(0, |failures| *failures) + 1;
                put(&mut state.failures, key.clone(), failures);
                failure_ttl(failures)
            }
        };
        let kept = Kept {
            until: Instant::now() + ttl,
            found: found.clone(),
        };
        state.kept.shift_remove(key);
        put(&mut state.kept, key.clone(), kept);
    }

    /// `prLookupCache`: one lookup at a time for the same question.
    pub async fn look_up(
        &self,
        checkout: &PullRequests,
        asked: &Asked,
        refresh: Refresh,
    ) -> Looked {
        let cwd = checkout.git.cwd.clone();
        let epoch = self.epoch(&cwd);
        let key = Key {
            cwd,
            asked: asked.clone(),
            epoch,
        };
        if refresh != Refresh::Nothing
            && let Some(Ok(lookup)) = self.kept(&key)
            && (refresh == Refresh::Found || lookup.latest.is_none())
        {
            self.state().kept.shift_remove(&key);
        }
        let _turn = self.lookups.lock(key.clone()).await;
        if let Some(found) = self.kept(&key) {
            return found;
        }
        let found = checkout.look_up(asked).await.map(Arc::new);
        if let Ok(lookup) = &found
            && let Some(latest) = &lookup.latest
        {
            self.note_state(&checkout.definitions, latest);
        }
        self.keep(&key, &found);
        found
    }

    /// `lookupStatusPr`: the pull request to show, and its commit.
    async fn of_branch(
        &self,
        checkout: &PullRequests,
        asked: &Asked,
        is_default_branch: bool,
        refresh: Refresh,
    ) -> (Option<Value>, Option<String>) {
        let branch_key = (checkout.git.cwd.clone(), asked.branch.clone());
        let error = match self.look_up(checkout, asked, refresh).await {
            Ok(lookup) => {
                // On the default branch a merged one is usually a merge back, not this work.
                let latest = (lookup.latest.as_ref())
                    .filter(|pr| !is_default_branch || state_of(pr) == "open");
                let known = LastKnown {
                    pr: latest.map(status_pr),
                    head_sha: latest.and_then(|pr| pr.head_sha.clone()),
                    upstream_ref: asked.upstream_ref.clone(),
                    head_branch: lookup.head.context.head_branch.clone(),
                    remote_name: lookup.head.context.remote_name.clone(),
                    keys: lookup.head.keys.clone(),
                };
                let shown = (known.pr.clone(), known.head_sha.clone());
                put(&mut self.state().last_known, branch_key, known);
                return shown;
            }
            Err(error) => error.message,
        };
        tracing::warn!(error, branch = asked.branch, "a pull request lookup failed");
        let known = self.state().last_known.get(&branch_key).cloned();
        let Some(known) = known.filter(|known| known.pr.is_some()) else {
            return (None, None);
        };
        let upstream_ref = asked.upstream_ref.as_deref();
        match checkout.lookup_head(asked).await {
            Ok((head, _)) if known.is_of(upstream_ref, &head) => (known.pr, known.head_sha),
            _ => (None, None),
        }
    }
}

impl Server {
    /// Squash and rebase merges land new commits, so HEAD is never reachable from the base.
    async fn is_shipped(
        &self,
        checkout: &PullRequests,
        details: &Value,
        pr: Option<&Value>,
        head_sha: Option<&str>,
    ) -> bool {
        let (Some(pr), Some(head_sha)) = (pr, head_sha) else {
            return false;
        };
        if pr["state"] != "merged" {
            return false;
        }
        let (host, cwd) = (&checkout.git.host, checkout.git.cwd.as_str());
        let default_branch = match details["defaultBranch"].as_str() {
            Some(branch) => Some(branch.to_owned()),
            None => match host.resolve_primary_remote_name(cwd).await {
                Ok(remote) => {
                    let branch = resolve_default_branch_name(host.executable(), cwd, &remote).await;
                    branch.unwrap_or(None)
                }
                Err(_) => None,
            },
        };
        let is_into_default = match &default_branch {
            Some(branch) => pr["baseRef"] == branch.as_str(),
            None => pr["baseRef"] == "main" || pr["baseRef"] == "master",
        };
        is_into_default && host.resolve_commit(cwd, "HEAD").await.as_deref() == Ok(head_sha)
    }

    pub(super) async fn pull_request_status(&self, input: &Value) -> Answer {
        let cwd = text(input, "cwd")?;
        let details = &input["details"];
        if details["isRepo"] != true {
            return Ok(Value::Null);
        }
        let mut pr = None;
        let mut is_shipped = false;
        if let Some(branch) = details["branch"].as_str()
            && details["hasPrimaryRemote"] == true
        {
            let named = |key: &str| details[key].as_str().map(str::to_owned);
            let asked = Asked {
                branch: branch.to_owned(),
                upstream_ref: named("upstreamRef"),
                default_branch: named("defaultBranch"),
                is_local: true,
                remote_name: None,
            };
            // `forget` counts under the real path, whatever spelling a caller has.
            let checkout = self.pull_requests_at(&real_path(cwd).await)?;
            let is_default = details["isDefaultBranch"] == true;
            let refresh = if input["refreshMissingPullRequest"] == true {
                Refresh::Missing
            } else {
                Refresh::Nothing
            };
            let found = self
                .pull_requests
                .of_branch(&checkout, &asked, is_default, refresh);
            let (found, head_sha) = found.await;
            is_shipped = self
                .is_shipped(&checkout, details, found.as_ref(), head_sha.as_deref())
                .await;
            pr = found;
        }
        let zero_if = |is_zero: bool, key: &str| {
            if is_zero {
                json!(0)
            } else {
                details[key].clone()
            }
        };
        let has_upstream = details["hasUpstream"] == true;
        Ok(json!({
            "hasUpstream": has_upstream,
            // Without an upstream this counts against the base.
            "aheadCount": zero_if(is_shipped && !has_upstream, "aheadCount"),
            "behindCount": details["behindCount"],
            "aheadOfDefaultCount": zero_if(is_shipped, "aheadOfDefaultCount"),
            "pr": pr,
        }))
    }
}
