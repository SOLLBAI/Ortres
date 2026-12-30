//! Calls from ortresd into the Node server it started, for what only Node can
//! do (forge lookups, say). They ride the socket Node already holds to the
//! internal listener: Node subscribes to `internal.vcs.nodeRequests`, which
//! carries `{id, tag, payload}`, and answers each with `internal.vcs.answer`.
//!
//! A call fails at once while Node is not subscribed, and as soon as its
//! subscription ends; its caller then hands the work back to Node. The newest
//! subscription wins, since a reconnected Node may subscribe before its old
//! socket is seen closing. At most `MAX_PENDING` calls wait at a time, so a
//! Node that stops acknowledging cannot grow what is queued here.

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{StreamExt, stream};
use ortres_protocol::{CauseReason, Exit, Failure};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc, oneshot};

/// Values in the pieces an RPC subscription sends them in.
pub type ChunkStream = BoxStream<'static, Result<Vec<Value>, Failure>>;

pub const MAX_PENDING: usize = 64;

#[derive(Clone, Debug, PartialEq)]
pub enum NodeCallError {
    /// Node holds no subscription.
    NotConnected,
    /// `MAX_PENDING` calls are already waiting.
    Busy,
    /// The subscription the request went out on ended first.
    Disconnected,
    TimedOut,
    /// Node answered with a failure.
    Failed(Vec<CauseReason>),
}

type Answer = Result<Value, NodeCallError>;

struct Link {
    generation: u64,
    requests: mpsc::Sender<Value>,
}

struct Pending {
    generation: u64,
    answer: oneshot::Sender<Answer>,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    generations: u64,
    link: Option<Link>,
    pending: HashMap<u64, Pending>,
}

impl Inner {
    fn fail_generation(&mut self, generation: u64) {
        let ended: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.generation == generation)
            .map(|(id, _)| *id)
            .collect();
        for id in ended {
            if let Some(pending) = self.pending.remove(&id) {
                let _ = pending.answer.send(Err(NodeCallError::Disconnected));
            }
        }
    }
}

/// Answers `tag` in this process, or `None` for a tag it leaves to Node.
pub type AnswerHere = Box<
    dyn Fn(&str, &Value) -> Option<BoxFuture<'static, Result<Value, Vec<CauseReason>>>>
        + Send
        + Sync,
>;

#[derive(Default)]
pub struct NodeCalls {
    inner: Arc<Mutex<Inner>>,
    here: Arc<OnceLock<AnswerHere>>,
    turns: Option<Semaphore>,
}

impl NodeCalls {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `internal.vcs.nodeRequests`: the requests for Node, one per value. It
    /// replaces any earlier subscription, whose stream ends.
    pub fn subscribe(self: &Arc<Self>) -> ChunkStream {
        let (sender, requests) = mpsc::channel(MAX_PENDING);
        let generation = {
            let mut inner = self.inner();
            inner.generations += 1;
            let generation = inner.generations;
            let replaced = inner.link.replace(Link {
                generation,
                requests: sender,
            });
            if let Some(replaced) = replaced {
                inner.fail_generation(replaced.generation);
            }
            generation
        };
        let subscription = Subscription {
            calls: self.clone(),
            generation,
        };
        stream::unfold(
            (requests, subscription),
            |(mut requests, subscription)| async move {
                let request = requests.recv().await?;
                Some((Ok(vec![request]), (requests, subscription)))
            },
        )
        .boxed()
    }

    /// The same calls for a part whose clients decide how many it makes. Past `limit` they wait for
    /// their turn, so that part never takes the places of the others.
    pub fn limited(&self, limit: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::clone(&self.inner),
            here: Arc::clone(&self.here),
            turns: Some(Semaphore::new(limit)),
        })
    }

    /// Has `answer` asked before Node, for a server that runs without one. Only the first counts.
    pub fn answer_here(&self, answer: AnswerHere) {
        let _ = self.here.set(answer);
    }

    /// Whether this process answers in place of Node.
    pub fn answers_here(&self) -> bool {
        self.here.get().is_some()
    }

    /// The answer of this process to `tag`, or `None` where that is for Node.
    pub fn ask_here(
        &self,
        tag: &str,
        payload: &Value,
    ) -> Option<BoxFuture<'static, Result<Value, Vec<CauseReason>>>> {
        self.here.get().and_then(|here| here(tag, payload))
    }

    /// Whether Node takes calls now.
    pub fn is_connected(&self) -> bool {
        self.inner().link.is_some()
    }

    /// Asks Node to run `tag` and waits up to `timeout` for its answer.
    pub async fn call(&self, tag: &str, payload: Value, timeout: Duration) -> Answer {
        tokio::time::timeout(timeout, self.ask(tag, payload))
            .await
            .unwrap_or(Err(NodeCallError::TimedOut))
    }

    async fn ask(&self, tag: &str, payload: Value) -> Answer {
        if let Some(answer) = self.ask_here(tag, &payload) {
            return answer.await.map_err(NodeCallError::Failed);
        }
        let _turn = match &self.turns {
            None => None,
            Some(turns) => turns.acquire().await.ok(),
        };
        let (id, answer) = {
            let mut inner = self.inner();
            let Some((generation, requests)) = inner
                .link
                .as_ref()
                .map(|link| (link.generation, link.requests.clone()))
            else {
                return Err(NodeCallError::NotConnected);
            };
            if inner.pending.len() >= MAX_PENDING {
                return Err(NodeCallError::Busy);
            }
            inner.next_id += 1;
            let id = inner.next_id;
            let request = json!({ "id": id, "tag": tag, "payload": payload });
            requests.try_send(request).map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => NodeCallError::Busy,
                mpsc::error::TrySendError::Closed(_) => NodeCallError::Disconnected,
            })?;
            let (sender, answer) = oneshot::channel();
            inner.pending.insert(
                id,
                Pending {
                    generation,
                    answer: sender,
                },
            );
            (id, answer)
        };
        let _forget = Forget { calls: self, id };
        answer.await.unwrap_or(Err(NodeCallError::Disconnected))
    }

    /// `internal.vcs.answer`. An answer nobody waits for any more is dropped.
    pub fn answer(&self, id: u64, exit: Exit) {
        let Some(pending) = self.inner().pending.remove(&id) else {
            return;
        };
        let _ = pending.answer.send(match exit {
            Exit::Success(value) => Ok(value),
            Exit::Failure(reasons) => Err(NodeCallError::Failed(reasons)),
        });
    }

    #[cfg(test)]
    fn pending(&self) -> usize {
        self.inner().pending.len()
    }
}

/// Ends a subscription's calls when its stream is dropped, as when Node's socket closes.
struct Subscription {
    calls: Arc<NodeCalls>,
    generation: u64,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut inner = self.calls.inner();
        if inner
            .link
            .as_ref()
            .is_some_and(|link| link.generation == self.generation)
        {
            inner.link = None;
        }
        inner.fail_generation(self.generation);
    }
}

/// Removes a call that timed out or whose caller went away.
struct Forget<'a> {
    calls: &'a NodeCalls,
    id: u64,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.calls.inner().pending.remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;
    use pretty_assertions::{assert_eq, assert_ne};

    const LONG: Duration = Duration::from_secs(30);

    fn id_of(request: &Value) -> u64 {
        request
            .get("id")
            .and_then(Value::as_u64)
            .unwrap_or_default()
    }

    async fn next(requests: &mut ChunkStream) -> Value {
        match requests.next().await {
            Some(Ok(mut batch)) if batch.len() == 1 => batch.remove(0),
            // Fails the test's next assertion on the request.
            _ => Value::Null,
        }
    }

    #[tokio::test]
    async fn fails_fast_without_node() {
        let calls = NodeCalls::default();
        assert!(!calls.is_connected());
        assert!(!calls.answers_here());
        assert_eq!(
            calls.call("x", Value::Null, LONG).await,
            Err(NodeCallError::NotConnected)
        );
    }

    #[tokio::test]
    async fn answers_here_what_it_was_told_to() {
        let calls = NodeCalls::default();
        let part = calls.limited(1);
        calls.answer_here(Box::new(|tag, payload| {
            let answer = match tag {
                "here" => Ok(payload.clone()),
                "failing" => Err(vec![CauseReason::Die(json!("no"))]),
                _ => return None,
            };
            Some(futures::future::ready(answer).boxed())
        }));
        assert!(part.answers_here());
        assert_eq!(part.call("here", json!(1), LONG).await, Ok(json!(1)));
        assert_eq!(
            calls.call("failing", Value::Null, LONG).await,
            Err(NodeCallError::Failed(vec![CauseReason::Die(json!("no"))]))
        );
        assert_eq!(
            calls.call("other", Value::Null, LONG).await,
            Err(NodeCallError::NotConnected)
        );
    }

    #[tokio::test]
    async fn answers_by_id_in_any_order() {
        let calls = Arc::new(NodeCalls::default());
        let mut requests = calls.subscribe();
        let first = tokio::spawn({
            let calls = calls.clone();
            async move { calls.call("t", json!(1), LONG).await }
        });
        let a = next(&mut requests).await;
        assert_eq!(a.get("tag"), Some(&json!("t")));
        assert_eq!(a.get("payload"), Some(&json!(1)));
        let second = tokio::spawn({
            let calls = calls.clone();
            async move { calls.call("t", json!(2), LONG).await }
        });
        let b = next(&mut requests).await;
        calls.answer(id_of(&b), Exit::Success(json!("b")));
        calls.answer(id_of(&a), Exit::die("no"));
        calls.answer(999, Exit::Success(json!("nobody")));
        assert_eq!(second.await.ok(), Some(Ok(json!("b"))));
        assert_eq!(
            first.await.ok(),
            Some(Err(NodeCallError::Failed(vec![CauseReason::Die(json!(
                "no"
            ))])))
        );
        assert_eq!(calls.pending(), 0);
    }

    #[tokio::test]
    async fn a_dropped_subscription_fails_its_calls_at_once() {
        let calls = Arc::new(NodeCalls::default());
        let mut requests = calls.subscribe();
        assert!(calls.is_connected());
        let call = tokio::spawn({
            let calls = calls.clone();
            async move { calls.call("t", Value::Null, LONG).await }
        });
        assert_ne!(next(&mut requests).await, Value::Null);
        drop(requests);
        assert!(!calls.is_connected());
        assert_eq!(call.await.ok(), Some(Err(NodeCallError::Disconnected)));
        assert_eq!(
            calls.call("t", Value::Null, LONG).await,
            Err(NodeCallError::NotConnected)
        );
    }

    #[tokio::test]
    async fn a_new_subscription_replaces_the_old_one() {
        let calls = Arc::new(NodeCalls::default());
        let mut old = calls.subscribe();
        let call = tokio::spawn({
            let calls = calls.clone();
            async move { calls.call("t", Value::Null, LONG).await }
        });
        let request = next(&mut old).await;
        let mut new = calls.subscribe();
        assert_eq!(call.await.ok(), Some(Err(NodeCallError::Disconnected)));
        // The old stream ends, and its late answer is ignored.
        assert!(old.next().await.is_none());
        calls.answer(id_of(&request), Exit::Success(Value::Null));
        drop(old);
        let call = tokio::spawn({
            let calls = calls.clone();
            async move { calls.call("t", Value::Null, LONG).await }
        });
        let request = next(&mut new).await;
        calls.answer(id_of(&request), Exit::Success(json!("new")));
        assert_eq!(call.await.ok(), Some(Ok(json!("new"))));
    }

    #[tokio::test]
    async fn times_out_and_forgets_the_call() {
        let calls = Arc::new(NodeCalls::default());
        let _requests = calls.subscribe();
        assert_eq!(
            calls
                .call("t", Value::Null, Duration::from_millis(10))
                .await,
            Err(NodeCallError::TimedOut)
        );
        assert_eq!(calls.pending(), 0);
    }

    #[tokio::test]
    async fn refuses_calls_past_the_bound_when_node_stops_reading() {
        let calls = Arc::new(NodeCalls::default());
        let _requests = calls.subscribe();
        let mut waiting = Vec::new();
        for _ in 0..MAX_PENDING {
            let calls = calls.clone();
            waiting.push(tokio::spawn(async move {
                calls.call("t", Value::Null, LONG).await
            }));
        }
        while calls.pending() < MAX_PENDING {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            calls.call("t", Value::Null, LONG).await,
            Err(NodeCallError::Busy)
        );
        for call in waiting {
            call.abort();
        }
    }

    #[tokio::test]
    async fn a_limited_part_leaves_places_to_the_others() {
        let calls = Arc::new(NodeCalls::default());
        let mut requests = calls.subscribe();
        let part = calls.limited(2);
        let flood: Vec<_> = (0..2 * MAX_PENDING)
            .map(|_| {
                let part = part.clone();
                tokio::spawn(async move { part.call("part", Value::Null, LONG).await })
            })
            .collect();
        let held = [next(&mut requests).await, next(&mut requests).await];
        assert_eq!(calls.pending(), 2);

        let other = {
            let calls = calls.clone();
            tokio::spawn(async move { calls.call("other", Value::Null, LONG).await })
        };
        let request = next(&mut requests).await;
        assert_eq!(request.get("tag"), Some(&json!("other")));
        calls.answer(id_of(&request), Exit::Success(Value::Null));
        assert_eq!(other.await.ok(), Some(Ok(Value::Null)));

        for request in &held {
            calls.answer(id_of(request), Exit::Success(Value::Null));
        }
        for _ in held.len()..flood.len() {
            let request = next(&mut requests).await;
            calls.answer(id_of(&request), Exit::Success(Value::Null));
        }
        for call in flood {
            assert_eq!(call.await.ok(), Some(Ok(Value::Null)));
        }
    }
}
