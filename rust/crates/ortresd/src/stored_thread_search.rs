//! [`ThreadSearches`] over the database. Node hydrates an imported v1 transcript before it
//! searches, which writes, so a thread whose transcript is still pending is Node's.

use std::sync::{Arc, OnceLock};

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{self, BoxStream, StreamExt};
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_find::{
    OrchestrationV2SearchThreadInput, OrchestrationV2SearchThreadResult, ThreadFind,
};
use ortres_store::control_reads::{ControlReadError, ReadCause};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::db::Store;
use crate::orchestration_thread_search::{ThreadSearches, read_index};

type SearchFrame = Result<OrchestrationV2SearchThreadResult, OrchestratorError>;

fn projection_error(thread_id: &str, cause: ControlReadError) -> OrchestratorError {
    OrchestratorError::Projection {
        thread_id: thread_id.to_owned(),
        cause: Some(Box::new(cause)),
    }
}

/// The search is Node's.
fn handed_back(thread_id: &str) -> OrchestratorError {
    let cause = ControlReadError::read(thread_id, ReadCause::HandBack);
    projection_error(thread_id, cause)
}

/// Keeps the caches of one `makeThreadFind` for the life of the process.
#[derive(Default)]
pub struct StoredThreadSearch {
    opened: OnceLock<(SqlClient, ThreadFind)>,
}

impl StoredThreadSearch {
    fn open(&self, db: &Store) -> Option<(SqlClient, ThreadFind)> {
        if let Some(opened) = self.opened.get() {
            return Some(opened.clone());
        }
        let sql = SqlClient::new(db.open_separate()?.into_connection());
        let find = ThreadFind::new(sql.clone(), read_index());
        Some(self.opened.get_or_init(|| (sql, find)).clone())
    }

    pub fn over(self: &Arc<Self>, db: Arc<Store>) -> StoredSearches {
        StoredSearches {
            search: Arc::clone(self),
            db,
        }
    }
}

pub struct StoredSearches {
    search: Arc<StoredThreadSearch>,
    db: Arc<Store>,
}

/// The finder of a thread whose transcript Node has no more to write.
async fn finder(
    search: &StoredThreadSearch,
    db: &Store,
    thread_id: &str,
) -> Result<ThreadFind, OrchestratorError> {
    let Some((sql, find)) = search.open(db) else {
        return Err(handed_back(thread_id));
    };
    let pending = sql
        .read(|connection| {
            crate::thread_projection_rpcs::pending_legacy_transcript(connection, thread_id)
        })
        .await;
    match pending {
        Some(false) => Ok(find),
        _ => Err(handed_back(thread_id)),
    }
}

impl ThreadSearches for StoredSearches {
    // Reading and parsing a long thread takes a while, and the runtime has one thread.
    fn search_thread(&self, input: OrchestrationV2SearchThreadInput) -> BoxFuture<'_, SearchFrame> {
        let (search, db) = (Arc::clone(&self.search), Arc::clone(&self.db));
        let runtime = Handle::current();
        let found = tokio::task::spawn_blocking(move || {
            runtime.block_on(async move {
                let thread_id = input.thread_id.clone();
                let find = finder(&search, &db, &thread_id).await?;
                let found = find.search_thread(input).await;
                found.map_err(|cause| projection_error(&thread_id, cause))
            })
        });
        async move { found.await.unwrap_or_else(|_| Err(handed_back(""))) }.boxed()
    }

    fn search_thread_stream(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> BoxStream<'_, SearchFrame> {
        let (search, db) = (Arc::clone(&self.search), Arc::clone(&self.db));
        let (sender, mut frames) = mpsc::channel::<SearchFrame>(1);
        let runtime = Handle::current();
        tokio::task::spawn_blocking(move || {
            runtime.block_on(async move {
                let thread_id = input.thread_id.clone();
                let find = match finder(&search, &db, &thread_id).await {
                    Ok(find) => find,
                    Err(error) => {
                        let _ = sender.send(Err(error)).await;
                        return;
                    }
                };
                let mut found = find.search_thread_stream(input);
                loop {
                    // A search nobody waits for stops at its next row.
                    let frame = tokio::select! {
                        biased;
                        () = sender.closed() => break,
                        frame = found.next() => frame,
                    };
                    let Some(frame) = frame else { break };
                    let frame = frame.map_err(|cause| projection_error(&thread_id, cause));
                    if sender.send(frame).await.is_err() {
                        break;
                    }
                }
            });
        });
        stream::poll_fn(move |context| frames.poll_recv(context)).boxed()
    }
}
