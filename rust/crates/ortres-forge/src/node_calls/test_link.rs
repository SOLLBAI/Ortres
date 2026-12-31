//! For tests: the requests of a [`NodeCalls`] as a stream that the test answers one by one.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};

use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_protocol::{CauseReason, Exit};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::{AnswerHere, ChunkStream, NodeCalls};

type Answering = futures::future::BoxFuture<'static, Result<Value, Vec<CauseReason>>>;

type Waiting = oneshot::Sender<Result<Value, Vec<CauseReason>>>;

static PENDING: LazyLock<Mutex<HashMap<u64, (u64, Waiting)>>> = LazyLock::new(Mutex::default);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn pending() -> std::sync::MutexGuard<'static, HashMap<u64, (u64, Waiting)>> {
    PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn fail(link: u64) {
    pending().retain(|_, (of, _)| *of != link);
}

impl NodeCalls {
    pub(super) fn ask_link(&self, tag: &str, payload: &Value) -> Option<Answering> {
        let link = self.link.lock().unwrap_or_else(PoisonError::into_inner);
        link.as_ref().and_then(|(_, ask)| ask(tag, payload))
    }
}

/// Fails what still waits when the stream of requests is dropped.
struct Link(u64);

impl Drop for Link {
    fn drop(&mut self) {
        fail(self.0);
    }
}

pub trait FakeLink {
    /// Each request as `{id, tag, payload}` that `call` makes for a tag nothing here knows, one
    /// per value. A later one takes over, and what still waits on the earlier one fails.
    fn subscribe(&self) -> ChunkStream;

    /// An answer nobody waits for is dropped.
    fn answer(&self, id: u64, exit: Exit);
}

impl FakeLink for NodeCalls {
    fn subscribe(&self) -> ChunkStream {
        let (sender, requests) = mpsc::unbounded_channel();
        let link = NEXT.fetch_add(1, Ordering::Relaxed);
        let ask: AnswerHere = Box::new(move |tag, payload| {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let request = json!({ "id": id, "tag": tag, "payload": payload });
            let (answer, answered) = oneshot::channel();
            pending().insert(id, (link, answer));
            sender.send(request).ok()?;
            let gone = || Err(vec![CauseReason::Die(json!("nobody answers"))]);
            Some(
                answered
                    .map(move |answer| answer.unwrap_or_else(|_| gone()))
                    .boxed(),
            )
        });
        let replaced = {
            let mut current = self.link.lock().unwrap_or_else(PoisonError::into_inner);
            current.replace((link, ask))
        };
        if let Some((replaced, _)) = replaced {
            fail(replaced);
        }
        stream::unfold((requests, Link(link)), |(mut requests, link)| async move {
            let request = requests.recv().await?;
            Some((Ok(vec![request]), (requests, link)))
        })
        .boxed()
    }

    fn answer(&self, id: u64, exit: Exit) {
        let Some((_, waiting)) = pending().remove(&id) else {
            return;
        };
        let _ = waiting.send(match exit {
            Exit::Success(value) => Ok(value),
            Exit::Failure(reasons) => Err(reasons),
        });
    }
}
