//! Server message search: `useThreadSearch` and `visibleThreadSearch` of the web app.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use ortres_shared::palette_search::{MessageSearchHit, fold_search_query, message_search_tokens};
use serde_json::Value;
use tokio::task::AbortHandle;

pub const METHOD: &str = "orchestration.searchThreads";
/// `THREAD_SEARCH_DEBOUNCE_MS`.
const DEBOUNCE_SECONDS: f64 = 0.12;
/// `THREAD_SEARCH_QUERY_MAX_LENGTH`, in UTF-16 units.
const QUERY_MAX_LENGTH: usize = 200;

/// One `OrchestrationThreadSearchMatch`.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub thread_id: String,
    pub snippet: String,
    pub quality: Option<f64>,
    pub hits: Option<f64>,
    pub created_at: Option<String>,
}

impl MessageSearchHit for Hit {
    fn quality(&self) -> Option<f64> {
        self.quality
    }
    fn hits(&self) -> Option<f64> {
        self.hits
    }
    fn message_created_at(&self) -> Option<&str> {
        self.created_at.as_deref()
    }
}

/// The matches of an `OrchestrationSearchThreadsResult`; `None` when it is not one.
pub fn parse_matches(result: &Value) -> Option<Vec<Hit>> {
    let parse = |hit: &Value| {
        Some(Hit {
            thread_id: hit.get("threadId")?.as_str()?.to_owned(),
            snippet: hit.get("snippet")?.as_str()?.to_owned(),
            quality: hit.get("quality").and_then(Value::as_f64),
            hits: hit.get("hits").and_then(Value::as_f64),
            created_at: hit
                .get("messageCreatedAt")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
    };
    result
        .get("matches")?
        .as_array()?
        .iter()
        .map(parse)
        .collect()
}

/// The query as it is sent: trimmed and cut to what the server accepts.
pub fn server_query(query: &str) -> &str {
    let query = query.trim();
    let mut units = 0;
    let end = query
        .char_indices()
        .find(|(_, character)| {
            units += character.len_utf16();
            units > QUERY_MAX_LENGTH
        })
        .map_or(query.len(), |(index, _)| index);
    query[..end].trim_end()
}

/// The failure text of a request, or its matches.
pub type Reply = Result<Vec<Hit>, String>;

/// A request on its way. Dropping it cancels it, so its answer can never be read.
pub struct Flight {
    pub reply: Receiver<Reply>,
    pub task: Option<AbortHandle>,
}

impl Drop for Flight {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

#[derive(Default)]
pub struct MessageSearch {
    typed: String,
    typed_at: f64,
    flight: Option<(String, Flight)>,
    settled: Option<(String, Arc<Vec<Hit>>)>,
    failed: Option<(String, String)>,
    /// Changes whenever the shown matches do.
    pub generation: u64,
}

impl MessageSearch {
    fn settle(&mut self, query: String, reply: Reply) {
        match reply {
            Ok(hits) => {
                self.settled = Some((query, Arc::new(hits)));
                self.failed = None;
            }
            Err(error) => {
                self.settled = None;
                self.failed = Some((query, error));
            }
        }
        self.generation += 1;
    }

    /// Reads an answer and sends the request the query is due, at most one per pause in typing.
    /// Returns how long until the next one is due. `send` is `None` without a connection.
    pub fn update(
        &mut self,
        query: &str,
        now: f64,
        send: Option<&dyn Fn(&str) -> Flight>,
    ) -> Option<Duration> {
        if let Some((sent, flight)) = &self.flight {
            let reply = match flight.reply.try_recv() {
                Ok(reply) => Some(reply),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err(String::new())),
            };
            if let Some(reply) = reply {
                let sent = sent.clone();
                self.flight = None;
                self.settle(sent, reply);
            }
        }
        let query = server_query(query);
        // The server needs a word of three or more letters to match messages.
        let send = send.filter(|_| !message_search_tokens(query).long.is_empty());
        let Some(send) = send else {
            if self.settled.is_some() || self.failed.is_some() {
                self.generation += 1;
            }
            (self.flight, self.settled, self.failed) = (None, None, None);
            self.typed.clear();
            return None;
        };
        if self.typed != query {
            query.clone_into(&mut self.typed);
            self.typed_at = now;
        }
        let answered = self.settled.as_ref().is_some_and(|(held, _)| held == query)
            || self.failed.as_ref().is_some_and(|(held, _)| held == query);
        if answered {
            self.flight = None;
            return None;
        }
        if self.flight.as_ref().is_some_and(|(held, _)| held == query) {
            return None;
        }
        // The answer for an older query is no longer wanted.
        self.flight = None;
        let wait = DEBOUNCE_SECONDS - (now - self.typed_at);
        if wait > 0.0 {
            return Some(Duration::from_secs_f64(wait));
        }
        self.flight = Some((query.to_owned(), send(query)));
        None
    }

    /// The matches to show for `query`, with the query they answer: its own, or those of a query
    /// it refines or widens, so rows do not blink on every keystroke.
    pub fn visible(&self, query: &str) -> Option<(&str, &Arc<Vec<Hit>>)> {
        let (held, hits) = self.settled.as_ref()?;
        let current = fold_search_query(server_query(query));
        let before = fold_search_query(held);
        let related = !current.is_empty()
            && !before.is_empty()
            && (current.starts_with(&before) || before.starts_with(&current));
        related.then_some((held.as_str(), hits))
    }

    pub fn is_pending(&self, query: &str) -> bool {
        let query = server_query(query);
        self.typed == query
            && self.settled.as_ref().is_none_or(|(held, _)| held != query)
            && self.failed.as_ref().is_none_or(|(held, _)| held != query)
    }

    /// The server's text when the search for `query` failed; empty when it sent none.
    pub fn failure(&self, query: &str) -> Option<&str> {
        let (held, error) = self.failed.as_ref()?;
        (held == server_query(query)).then_some(error.as_str())
    }
}
