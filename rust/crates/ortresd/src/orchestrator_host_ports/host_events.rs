//! The changes that only Node sees and ortresd's background services wait for
//! (OrtresdHostFeeds.ts). Node tells of a feed only while it is followed here.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use ortres_protocol::{Failure, Router};
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::node_calls::NodeCalls;

const HOST_EVENT: &str = "internal.orchestration.hostEvent";
pub(crate) const FOLLOW: &str = "orchestrationFollow";
pub(crate) const UNFOLLOW: &str = "orchestrationUnfollow";
const TIMEOUT: Duration = Duration::from_secs(10);
/// A restarted Node follows nothing until it is asked again. The services' own sweeps make up for
/// what it did not tell in between.
const ASK_AGAIN: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_secs(1);

type Feeds = HashMap<String, mpsc::UnboundedSender<Value>>;

static FEEDS: LazyLock<Mutex<Feeds>> = LazyLock::new(Mutex::default);

fn feeds() -> MutexGuard<'static, Feeds> {
    FEEDS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Answers whether the feed is followed.
pub(crate) fn receive(mut payload: Value) -> Result<Value, Failure> {
    let value = payload["value"].take();
    let (Some(id), Some(ended)) = (payload["id"].as_str(), payload["ended"].as_bool()) else {
        let message = format!("Invalid payload for {HOST_EVENT}");
        return Err(Failure::Die(json!(message)));
    };
    let mut feeds = feeds();
    let follows = if ended {
        feeds.remove(id).is_some()
    } else {
        feeds.get(id).is_some_and(|feed| feed.send(value).is_ok())
    };
    Ok(json!(follows))
}

pub fn routes(router: Router) -> Router {
    router.unary(HOST_EVENT, |payload, _| {
        std::future::ready(receive(payload)).boxed()
    })
}

struct Following {
    id: String,
    node: Arc<NodeCalls>,
    asking: AbortHandle,
}

impl Drop for Following {
    fn drop(&mut self) {
        self.asking.abort();
        if feeds().remove(&self.id).is_none() {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let (node, id) = (Arc::clone(&self.node), json!({ "id": self.id }));
            // Unheard, Node stops at its next event, which nobody here follows.
            runtime.spawn(async move { node.call(UNFOLLOW, id, TIMEOUT).await });
        }
    }
}

/// Follows `feed`, a `Feed` of OrtresdHostFeeds.ts, from this call until the stream is dropped or
/// Node ends it. Call it inside a tokio runtime.
pub fn follow(node: &Arc<NodeCalls>, feed: Value) -> BoxStream<'static, Value> {
    let id = random_uuid_v4();
    let (sender, events) = mpsc::unbounded_channel();
    feeds().insert(id.clone(), sender);
    let (asked, asked_id) = (Arc::clone(node), id.clone());
    let asking = tokio::spawn(async move {
        while feeds().contains_key(&asked_id) {
            let payload = json!({ "id": asked_id, "feed": feed });
            let answer = asked.call(FOLLOW, payload, TIMEOUT).await;
            tokio::time::sleep(if answer.is_ok() { ASK_AGAIN } else { RETRY }).await;
        }
    });
    let following = Following {
        id,
        node: Arc::clone(node),
        asking: asking.abort_handle(),
    };
    stream::unfold((events, following), |(mut events, following)| async move {
        let event = events.recv().await?;
        Some((event, (events, following)))
    })
    .boxed()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_protocol::message::Exit;
    use pretty_assertions::assert_eq;

    use super::*;

    fn tell(id: &Value, value: Value, ended: bool) -> Value {
        receive(json!({ "id": id, "value": value, "ended": ended })).unwrap()
    }

    #[tokio::test]
    async fn takes_the_events_of_a_followed_feed_until_it_is_dropped() {
        let node = Arc::<NodeCalls>::default();
        let mut requests = node.subscribe();
        let mut next = async || {
            let request = requests.next().await.unwrap().unwrap().remove(0);
            node.answer(request["id"].as_u64().unwrap(), Exit::Success(Value::Null));
            request
        };
        let mut merges = follow(&node, json!({ "topic": "merges" }));
        let asked = next().await;
        assert_eq!(asked["tag"], json!(FOLLOW));
        assert_eq!(asked["payload"]["feed"], json!({ "topic": "merges" }));
        let id = asked["payload"]["id"].clone();
        assert_eq!(tell(&id, json!(1), false), json!(true));
        assert_eq!(tell(&id, json!(2), false), json!(true));
        assert_eq!(merges.next().await, Some(json!(1)));
        assert_eq!(merges.next().await, Some(json!(2)));
        drop(merges);
        let stopped = next().await;
        assert_eq!(stopped["tag"], json!(UNFOLLOW));
        assert_eq!(stopped["payload"], json!({ "id": id }));
        assert_eq!(tell(&id, json!(3), false), json!(false));
    }

    #[tokio::test]
    async fn ends_with_the_feed() {
        let node = Arc::<NodeCalls>::default();
        let mut requests = node.subscribe();
        let mut changes = follow(&node, json!({ "topic": "branches" }));
        let asked = requests.next().await.unwrap().unwrap().remove(0);
        let id = &asked["payload"]["id"];
        assert_eq!(tell(id, json!("last"), false), json!(true));
        assert_eq!(tell(id, Value::Null, true), json!(true));
        assert_eq!(changes.next().await, Some(json!("last")));
        assert_eq!(changes.next().await, None);
        assert!(receive(json!({ "id": id })).is_err());
    }
}
