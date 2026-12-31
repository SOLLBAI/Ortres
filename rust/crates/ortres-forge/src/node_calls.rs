//! What a part of the server asks of the others by tag and JSON payload, for those that the RPC
//! methods, the MCP tools and the scheduled tasks share with the parts below them.

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_protocol::{CauseReason, Failure};
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;

#[cfg(any(test, feature = "test-link"))]
pub mod test_link;

/// Values in the pieces an RPC subscription sends them in.
pub type ChunkStream = BoxStream<'static, Result<Vec<Value>, Failure>>;

#[derive(Clone, Debug, PartialEq)]
pub enum NodeCallError {
    /// Nobody answers the tag.
    NotConnected,
    /// Who answers is going away.
    Disconnected,
    TimedOut,
    /// The answer is a failure.
    Failed(Vec<CauseReason>),
}

type Answer = Result<Value, NodeCallError>;

/// Answers `tag`, or `None` for a tag it does not know.
pub type AnswerHere = Box<
    dyn Fn(&str, &Value) -> Option<BoxFuture<'static, Result<Value, Vec<CauseReason>>>>
        + Send
        + Sync,
>;

#[derive(Default)]
pub struct NodeCalls {
    here: OnceLock<AnswerHere>,
    #[cfg(any(test, feature = "test-link"))]
    link: std::sync::Mutex<Option<(u64, AnswerHere)>>,
}

impl NodeCalls {
    /// Only the first counts.
    pub fn answer_here(&self, answer: AnswerHere) {
        let _ = self.here.set(answer);
    }

    /// The answer to `tag`, or `None` where nobody knows it.
    pub fn ask_here(
        &self,
        tag: &str,
        payload: &Value,
    ) -> Option<BoxFuture<'static, Result<Value, Vec<CauseReason>>>> {
        self.here.get().and_then(|here| here(tag, payload))
    }

    /// Asks for `tag` and waits up to `timeout` for the answer.
    pub async fn call(&self, tag: &str, payload: Value, timeout: Duration) -> Answer {
        tokio::time::timeout(timeout, async {
            let answer = self.ask_here(tag, &payload);
            #[cfg(any(test, feature = "test-link"))]
            let answer = answer.or_else(|| self.ask_link(tag, &payload));
            let answer = answer.ok_or(NodeCallError::NotConnected)?;
            answer.await.map_err(NodeCallError::Failed)
        })
        .await
        .unwrap_or(Err(NodeCallError::TimedOut))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    const LONG: Duration = Duration::from_secs(30);

    #[tokio::test]
    async fn answers_what_it_was_told_to() {
        let calls = NodeCalls::default();
        assert_eq!(
            calls.call("here", Value::Null, LONG).await,
            Err(NodeCallError::NotConnected)
        );
        calls.answer_here(Box::new(|tag, payload| {
            let answer = match tag {
                "here" => Ok(payload.clone()),
                "failing" => Err(vec![CauseReason::Die(json!("no"))]),
                "never" => return Some(futures::future::pending().boxed()),
                _ => return None,
            };
            Some(futures::future::ready(answer).boxed())
        }));
        assert_eq!(calls.call("here", json!(1), LONG).await, Ok(json!(1)));
        assert_eq!(
            calls.call("failing", Value::Null, LONG).await,
            Err(NodeCallError::Failed(vec![CauseReason::Die(json!("no"))]))
        );
        assert_eq!(
            calls.call("other", Value::Null, LONG).await,
            Err(NodeCallError::NotConnected)
        );
        assert_eq!(
            calls
                .call("never", Value::Null, Duration::from_millis(10))
                .await,
            Err(NodeCallError::TimedOut)
        );
    }
}
