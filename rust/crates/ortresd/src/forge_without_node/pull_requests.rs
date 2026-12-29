//! The half of `PullRequestService.ts` that ortresd asks and tells through `OrtresdPullRequests.ts`
//! and `OrtresdBackgroundReads.ts`: which reads are old, and who is told of a merge or a changed
//! state. The reads themselves stay where they are, in `PullRequestLive`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::{BoxFuture, ready};
use futures::{FutureExt as _, StreamExt as _, stream};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use super::Answer;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::owned_tables::now_millis;
use crate::pull_request::pull_request_service::live::background::message_of;
use crate::pull_request::pull_request_service::pull_request_merge_event::supersedes_reading;
use crate::pull_request::pull_request_service::revalidate::{
    Epochs, REF_EPOCH_CAPACITY, make_room, ref_scope,
};
use crate::pull_request::pull_request_service::verdict_labels::operation_error;
use crate::pull_request::pull_request_sync_key::{PullRequestRef, pull_request_sync_key};
use crate::without_node::feeds::{Events, heard};

/// `canonicalRef`; `None` for a reference that no project serves.
pub type Canonical = Arc<dyn Fn(Value) -> BoxFuture<'static, Option<Value>> + Send + Sync>;
/// Tells the readers of a new revision.
type Notify = Arc<dyn Fn(i64) + Send + Sync>;

/// `PubSub.sliding(64)`.
const KEPT: usize = 64;
const READ: &str = "orchestrationPullRequestRead";

pub struct PullRequests {
    definitions: SourceControlDefinitionRegistry,
    canonical: Canonical,
    notify: Notify,
    /// Epochs restart with the process, so they name it.
    instance: i64,
    epochs: Mutex<Epochs>,
    merges: broadcast::Sender<Value>,
    states: broadcast::Sender<Value>,
}

fn part(value: &Value, keys: &[&str]) -> Value {
    keys.iter()
        .map(|key| ((*key).to_owned(), value[*key].clone()))
        .collect()
}

fn tell(sender: &broadcast::Sender<Value>, event: Value) {
    // Nobody may follow it.
    let _ = sender.send(event);
}

impl PullRequests {
    pub fn new(
        definitions: SourceControlDefinitionRegistry,
        canonical: Canonical,
        notify: Notify,
    ) -> Arc<Self> {
        Arc::new(Self {
            definitions,
            canonical,
            notify,
            instance: now_millis(),
            epochs: Mutex::default(),
            merges: broadcast::Sender::new(KEPT),
            states: broadcast::Sender::new(KEPT),
        })
    }

    fn epochs(&self) -> MutexGuard<'_, Epochs> {
        self.epochs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn feed(&self, topic: &str) -> Option<Events> {
        Some(match topic {
            "merges" => heard(self.merges.subscribe()),
            "pullRequestStates" => heard(self.states.subscribe()),
            // Asked for only where no project reads the pull request, which has no feed. It ends, so
            // that the next sweep asks again: the project may be read by then.
            "pullRequestChanges" => stream::empty().boxed(),
            _ => return None,
        })
    }

    /// `None` for what is about something else.
    pub fn answer(
        self: &Arc<Self>,
        tag: &str,
        payload: &Value,
    ) -> Option<BoxFuture<'static, Answer>> {
        let (owner, input) = (Arc::clone(self), payload.clone());
        let answer = match tag {
            "pullRequestEpochs" => owner.epochs_of(&input),
            "pullRequestListingEpochs" => owner.listing_epochs(&input),
            "pullRequestWritten" => {
                if input["succeeded"] == true {
                    owner.written(&input);
                }
                Value::Null
            }
            "pullRequestActed" => {
                owner.acted(&input);
                Value::Null
            }
            "pullRequestDetailRead" => {
                owner.detail_read(&input["reference"], &input["summary"]);
                Value::Null
            }
            "pullRequestStateChanged" => {
                tell(&owner.states, input);
                Value::Null
            }
            "orchestrationTurnEnded" => match input["projectId"].as_str() {
                Some(project_id) => {
                    owner.turn_ended(project_id);
                    Value::Null
                }
                None => return Some(ready(Err("Expected projectId".to_owned())).boxed()),
            },
            "pullRequestsInvalidated" => {
                return Some(async move { owner.invalidated(&input, true).await }.boxed());
            }
            "orchestrationPullRequestForget" => {
                return Some(async move { owner.invalidated(&input, false).await }.boxed());
            }
            READ => not_read(&input),
            _ => return None,
        };
        Some(ready(Ok(answer)).boxed())
    }

    /// `readEpochs`.
    fn epochs_of(&self, reference: &Value) -> Value {
        let epochs = self.epochs();
        json!({
            "instance": self.instance,
            "reads": epochs.of_ref(reference),
            "filesViewed": epochs.of_files_viewed(reference),
            "listings": epochs.listings,
            "everything": epochs.every_file_revision(),
        })
    }

    /// `readListingEpochs`.
    fn listing_epochs(&self, input: &Value) -> Value {
        let epochs = self.epochs();
        let pulls = input["refs"].as_array().into_iter().flatten();
        let pulls = pulls.map(|reference| {
            json!({
                "reads": epochs.of_ref(reference),
                "filesViewed": epochs.of_files_viewed(reference),
            })
        });
        json!({
            "instance": self.instance,
            "counter": epochs.counter,
            "listings": epochs.listings,
            "everything": epochs.every_file_revision(),
            "pulls": pulls.collect::<Vec<_>>(),
        })
    }

    /// `noteExternalWrite` of one that succeeded.
    fn written(&self, reference: &Value) {
        let revision = {
            let mut epochs = self.epochs();
            epochs.bump_ref(reference);
            epochs.bump_listings()
        };
        (self.notify)(revision);
    }

    /// `noteExternalAction`. A refusal means that readers hold a stale state, so it counts too.
    fn acted(&self, input: &Value) {
        if input["stack"] == true
            && let Some(project_id) = input["projectId"].as_str()
        {
            self.turn_ended(project_id);
        }
        self.written(input);
        if input["mergedAt"].is_string() {
            let merge = part(input, &["projectId", "repository", "number", "mergedAt"]);
            tell(&self.merges, merge);
        }
        if input["succeeded"] == true
            && let Ok(reference) = serde_json::from_value::<PullRequestRef>(input.clone())
            && let Some(key) = pull_request_sync_key(&self.definitions, &reference, None)
        {
            let key = json!({
                "host": key.host, "repository": key.repository, "number": key.number,
            });
            tell(&self.states, key);
        }
    }

    /// `refreshAfterTurn`.
    fn turn_ended(&self, project_id: &str) {
        let epoch = {
            let mut epochs = self.epochs();
            let epoch = epochs.next();
            epochs.bump_project(project_id, epoch);
            epoch
        };
        (self.notify)(epoch);
    }

    /// `invalidate`. A reference that no project serves has no reads to forget.
    async fn invalidated(&self, input: &Value, notifies: bool) -> Answer {
        let asked = input.get("reference").filter(|asked| !asked.is_null());
        let reference = match asked {
            Some(asked) => (self.canonical)(asked.clone()).await,
            None => None,
        };
        if input["filesViewedOnly"] == true {
            if let Some(reference) = &reference {
                self.epochs().bump_files_viewed(reference);
            }
            return Ok(Value::Null);
        }
        let revision = {
            let mut epochs = self.epochs();
            if let Some(reference) = &reference {
                epochs.bump_ref(reference);
            } else if asked.is_none() {
                epochs.bump_listings();
                epochs.bump_every_file_revision();
            }
            notifies.then(|| epochs.next())
        };
        if let Some(revision) = revision {
            (self.notify)(revision);
        }
        Ok(Value::Null)
    }

    /// `noteDetail`.
    fn detail_read(&self, reference: &Value, next: &Value) {
        let changed = {
            let mut epochs = self.epochs();
            if next["state"] == "merged" {
                epochs.note_merged(reference);
            }
            let scope = ref_scope(reference);
            let current = epochs.detail_states.get(&scope);
            if !supersedes_reading(current, next) {
                return;
            }
            let changed = current.is_none_or(|current| {
                current["state"] != next["state"] || current["isDraft"] != next["isDraft"]
            });
            epochs.detail_states.shift_remove(&scope);
            make_room(&mut epochs.detail_states, REF_EPOCH_CAPACITY);
            let reading = part(next, &["state", "isDraft", "updatedAt", "observedAt"]);
            epochs.detail_states.insert(scope, reading);
            changed
        };
        if changed && reference["host"].is_string() {
            tell(
                &self.states,
                part(reference, &["host", "repository", "number"]),
            );
        }
    }
}

/// Whoever asks reads GitHub itself; the other hosts have no pull request reader in ortresd yet.
pub fn not_read(input: &Value) -> Value {
    let operation = input["read"].as_str().unwrap_or(READ);
    let mut error = operation_error(
        operation,
        "This server cannot read the pull requests of this host.",
    );
    error["message"] = json!(message_of(&error));
    json!({ "error": error })
}
