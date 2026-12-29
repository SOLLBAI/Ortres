//! `OrtresdHostFeeds` for a server without Node: the changes its own parts tell of, under the ids
//! that `host_events::follow` gives them. A topic nothing here knows stays unanswered.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::AbortHandle;

use crate::node_calls::AnswerHere;
use crate::orchestrator_host_ports::host_events::{FOLLOW, UNFOLLOW, receive};

pub type Events = BoxStream<'static, Value>;
/// The events of a feed from now on, or `None` for a topic that is not known here.
pub type Open = Box<dyn Fn(&Value) -> Option<Events> + Send + Sync>;

/// What is sent from now on. One that falls behind loses the oldest.
pub fn heard(told: broadcast::Receiver<Value>) -> Events {
    stream::unfold(told, |mut told| async move {
        loop {
            match told.recv().await {
                Ok(event) => return Some((event, told)),
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    })
    .boxed()
}

type Followed = Arc<Mutex<HashMap<String, AbortHandle>>>;

fn locked(followed: &Followed) -> MutexGuard<'_, HashMap<String, AbortHandle>> {
    followed.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn tell(id: String, mut events: Events, followed: Followed) {
    let mut follows = true;
    while follows && let Some(value) = events.next().await {
        let told = receive(json!({ "id": id, "value": value, "ended": false }));
        follows = told.is_ok_and(|follows| follows == true);
    }
    let _ = receive(json!({ "id": id, "value": null, "ended": true }));
    locked(&followed).remove(&id);
}

/// For [`crate::node_calls::NodeCalls::answer_here`]. Has to be asked inside a tokio runtime.
pub fn answer_here(open: Open) -> AnswerHere {
    let followed = Followed::default();
    Box::new(move |tag, payload| {
        let id = payload["id"].as_str();
        match tag {
            FOLLOW => {
                let id = id?.to_owned();
                // Held until the task is in it, which removes itself at its end.
                let mut ids = locked(&followed);
                if let Entry::Vacant(new) = ids.entry(id.clone()) {
                    let events = open(&payload["feed"])?;
                    let telling = tokio::spawn(tell(id, events, Arc::clone(&followed)));
                    new.insert(telling.abort_handle());
                }
            }
            UNFOLLOW => locked(&followed).remove(id?)?.abort(),
            _ => return None,
        }
        Some(std::future::ready(Ok(Value::Null)).boxed())
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use pretty_assertions::assert_eq;
    use tokio::sync::mpsc;

    use super::*;
    use crate::node_calls::NodeCalls;
    use crate::orchestrator_host_ports::host_events::follow;

    #[tokio::test]
    async fn tells_a_follower_until_it_leaves_and_ends_with_the_feed() {
        let node = Arc::<NodeCalls>::default();
        // Closed once its feed is dropped.
        let (open_feeds, mut feeds) = mpsc::unbounded_channel::<mpsc::UnboundedSender<Value>>();
        node.answer_here(answer_here(Box::new(move |feed| {
            (feed["topic"] == "known").then(|| {
                let (tell, told) = mpsc::unbounded_channel();
                open_feeds.send(tell).unwrap();
                stream::unfold(told, |mut told| async { Some((told.recv().await?, told)) }).boxed()
            })
        })));

        let mut events = follow(&node, json!({ "topic": "known" }));
        let feed = feeds.recv().await.unwrap();
        feed.send(json!(1)).unwrap();
        feed.send(json!({ "two": 2 })).unwrap();
        assert_eq!(events.next().await, Some(json!(1)));
        assert_eq!(events.next().await, Some(json!({ "two": 2 })));
        drop(events);
        feed.closed().await;

        let mut events = follow(&node, json!({ "topic": "known" }));
        let feed = feeds.recv().await.unwrap();
        feed.send(json!("last")).unwrap();
        drop(feed);
        assert_eq!(events.next().await, Some(json!("last")));
        assert_eq!(events.next().await, None);

        let unknown = json!({ "id": "a", "feed": { "topic": "merges" } });
        assert!(
            node.call(FOLLOW, unknown, Duration::from_secs(30))
                .await
                .is_err()
        );
    }
}
