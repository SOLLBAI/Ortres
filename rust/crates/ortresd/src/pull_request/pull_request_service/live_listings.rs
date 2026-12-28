//! The methods of `live` that span projects, whose reads Node's listings epoch makes old, and what
//! Node is told of the details read here.

use std::sync::Arc;

use ortres_protocol::Failure;
use serde_json::{Value, json};

use super::effect_cache::lock;
use super::filter_options_limit::ProjectFilter;
use super::live::{NODE_TIMEOUT, PullRequestLive};
use super::pull_request_merge_event::{DETAIL_CACHE_CAPACITY, PullRequestService};
use super::verdict_labels::{SupportedProject, text};
use crate::methods::hand_back;
use crate::node_calls::NodeCalls;

const LIST: &str = "pullRequests.list";
const LIST_STATS: &str = "pullRequests.listStats";
const ROUTING_IDENTITY: &str = "pullRequests.routingIdentity";

pub(super) fn spans_projects(method: &str) -> bool {
    matches!(
        method,
        LIST | LIST_STATS | ROUTING_IDENTITY | "pullRequests.filterOptions"
    )
}

/// How a pull request is named to Node, and what its epochs are kept by.
fn reference(project_id: &Value, host: &Value, repository: &Value, number: &Value) -> Value {
    json!({ "projectId": project_id, "host": host, "repository": repository, "number": number })
}

pub(super) fn reference_in(project: &SupportedProject, number: &Value) -> Value {
    reference(
        &json!(project.id()),
        &json!(project.host),
        &json!(project.repository),
        number,
    )
}

pub(super) fn seen_key(reference: &Value) -> String {
    reference.to_string().to_lowercase()
}

/// When a listing filled the hover card of a pull request Node has not been asked about: the epoch
/// Node had reached before the read.
pub(super) struct Listed {
    instance: Value,
    counter: i64,
    observed_at: i64,
}

impl Listed {
    /// Whether nothing has made the pull request's reads old since. `now` is what Node says of it.
    pub(super) fn is_fresh(&self, now: &Value) -> bool {
        self.instance == now["instance"]
            && now["reads"]
                .as_i64()
                .is_some_and(|reads| reads <= self.counter)
    }
}

impl PullRequestLive {
    /// Hands back, before any host is asked, what a project on a host only Node serves is part of.
    async fn only_git_hub(&self, method: &str, input: &Value) -> Result<(), Failure> {
        let filter = if method == ROUTING_IDENTITY {
            ProjectFilter::host(&text(input, "host").to_lowercase())
        } else {
            ProjectFilter::of(input)
        };
        let workspace = self
            .rpc
            .pull_requests
            .list_workspace_projects(filter)
            .await
            .map_err(|_| hand_back())?;
        // Node has no provider for an unknown host either, so it says the same of one.
        let node_serves = workspace
            .unimplemented
            .iter()
            .any(|(_, kind, _)| kind != "unknown");
        let elsewhere = workspace
            .supported
            .iter()
            .any(|project| project.kind != "github");
        if node_serves || elsewhere {
            return Err(hand_back());
        }
        Ok(())
    }

    /// The pull requests `listStats` names. Node decides about one that has no project here.
    async fn listed_references(&self, input: &Value) -> Result<Vec<Value>, Failure> {
        let mut references = Vec::new();
        for wanted in input["refs"].as_array().into_iter().flatten() {
            let project = self
                .rpc
                .pull_requests
                .require_project(wanted)
                .await
                .map_err(|_| hand_back())?;
            if project.kind != "github" {
                return Err(hand_back());
            }
            references.push(reference_in(&project, &wanted["number"]));
        }
        Ok(references)
    }

    /// Answers a method that [`spans_projects`].
    pub(super) async fn call_across(
        &self,
        method: &str,
        input: &Value,
        payload: Value,
    ) -> Result<Value, Failure> {
        let work = async {
            let references = if method == LIST_STATS {
                self.listed_references(input).await?
            } else {
                self.only_git_hub(method, input).await?;
                Vec::new()
            };
            let now = self.catch_up_listings(&references).await?;
            let answer = self.rpc.call(method, payload).await?;
            if method == LIST {
                self.note_listed(&answer, &now);
            }
            Ok::<_, Failure>(answer)
        };
        self.rpc.pull_requests.with_shared_project_reads(work).await
    }

    /// Forgets the listings Node says are old, and the reads of `references`.
    async fn catch_up_listings(&self, references: &[Value]) -> Result<Value, Failure> {
        let now = self
            .node
            .call(
                "pullRequestListingEpochs",
                json!({ "refs": references }),
                NODE_TIMEOUT,
            )
            .await
            .map_err(|_| hand_back())?;
        let pulls = now["pulls"]
            .as_array()
            .filter(|pulls| pulls.len() == references.len())
            .ok_or_else(hand_back)?;
        self.forget_everything_old(&now).await;
        self.forget_listings_old(&now);
        for (reference, pull) in references.iter().zip(pulls) {
            let mut pull = pull.clone();
            pull["instance"] = now["instance"].clone();
            self.forget_reads_old(reference, &pull).await;
        }
        Ok(now)
    }

    /// Before every read, since a detail's line counts are held for the listings of its time.
    pub(super) fn forget_listings_old(&self, now: &Value) {
        let listings = json!([now["instance"], now["listings"]]);
        let mut seen = lock(&self.seen);
        if seen.listings != listings {
            lock(&self.rpc.pull_requests.0.epochs).bump_listings();
            seen.listings = listings;
        }
    }

    fn note_listed(&self, answer: &Value, now: &Value) {
        let Some(counter) = now["counter"].as_i64() else {
            return;
        };
        // As many as the service keeps a hover card of.
        let entries = answer["entries"].as_array().into_iter().flatten();
        let mut seen = lock(&self.seen);
        for entry in entries.take(DETAIL_CACHE_CAPACITY / 2) {
            let Some(observed_at) = entry["observedAt"].as_i64() else {
                continue;
            };
            let key = seen_key(&reference(
                &entry["projectId"],
                &entry["host"],
                &entry["repository"],
                &entry["number"],
            ));
            let instance = now["instance"].clone();
            let counter = match seen.listed.get(&key) {
                Some(held) if held.instance == instance && held.observed_at > observed_at => {
                    continue;
                }
                // The same read, answered to a caller who asked Node before it, or after.
                Some(held) if held.instance == instance && held.observed_at == observed_at => {
                    held.counter.min(counter)
                }
                _ => counter,
            };
            seen.listed.insert(
                key,
                Listed {
                    instance,
                    counter,
                    observed_at,
                },
            );
        }
    }
}

/// Node syncs its stored pull requests on what a detail says, so it hears of every newer one.
pub(super) fn tell_of_details(service: &PullRequestService, node: &Arc<NodeCalls>) {
    let node = Arc::clone(node);
    // Set once, by the only owner of the service.
    let _ = service.0.detail_readings.set(Box::new(move |reading| {
        let node = Arc::clone(&node);
        tokio::spawn(async move {
            // Unheard, the next sync reads the host itself.
            let _ = node
                .call("pullRequestDetailRead", reading, NODE_TIMEOUT)
                .await;
        });
    }));
}
