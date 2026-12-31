//! What a client shows about one environment, kept current over a [`Connection`]: its projects
//! and threads, and the timeline of each open thread. Ported from
//! `packages/client-runtime/src/state/{shell,shellReducer,threads,orchestrationV2Projection}.ts`.
//!
//! Reading a snapshot clones one `Arc`. The change callback runs after a new one is in place.
//!
//! Event sequences are global to the server, so one stream sees jumps in them; a jump is not a
//! gap. A stream resumes with `afterSequence`, and a server that cannot replay from there says
//! so (`snapshot-required`) or sends a snapshot, which replaces the rows held here.
mod id_table;
mod row;
mod shell_reducer;
mod shell_sync;
mod subscription;
mod thread_bodies;
mod thread_events;
mod thread_history;
mod thread_projection;
mod thread_state;
mod thread_sync;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod thread_tests;
mod thread_window;

use crate::connection::{AbortOnDrop, ChangeCallback, Connection, Link, lock};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

pub use row::Row;
pub use shell_reducer::{OlderSettled, ShellSnapshot};
pub use shell_sync::{ShellState, ShellStatus};
pub use thread_projection::{RowVisibility, Rows, ThreadProjection, VisibleRow};
pub use thread_state::{HistoryMeta, HistoryReach, ThreadState, ThreadStatus};
pub use thread_sync::{HistoryHold, HistoryRequest, HistoryResult, OpenThread};

/// The projects, threads and open timelines of one environment.
pub struct ClientStore {
    runtime: tokio::runtime::Handle,
    link: Link,
    on_change: ChangeCallback,
    shell: Arc<shell_sync::ShellCell>,
    threads: Mutex<HashMap<String, Weak<thread_sync::OpenThreadTask>>>,
    _shell_task: AbortOnDrop,
}

impl ClientStore {
    /// Starts following `connection` on `runtime`; both stop when the store is dropped.
    pub fn new(
        runtime: &tokio::runtime::Handle,
        connection: &Connection,
        on_change: ChangeCallback,
    ) -> Self {
        let link = connection.link();
        let shell = Arc::new(shell_sync::ShellCell::new(Arc::clone(&on_change)));
        let sync = shell_sync::ShellSync::new(Arc::clone(&shell), Arc::clone(&link.clocks));
        let task = runtime.spawn(subscription::follow(link.clone(), sync));
        Self {
            runtime: runtime.clone(),
            link,
            on_change,
            shell,
            threads: Mutex::default(),
            _shell_task: AbortOnDrop(task),
        }
    }

    /// Projects and threads as of now.
    pub fn shell(&self) -> Arc<ShellState> {
        self.shell.get()
    }

    /// Adds a page of older settled threads, read below the cut `before` for `scope` with
    /// `limit`, to the shell. False when the cut has changed since.
    pub fn add_older_settled_page(
        &self,
        before: &str,
        scope: &str,
        limit: usize,
        page: serde_json::Value,
    ) -> bool {
        self.shell
            .edit(|shell| shell.add_older_page(before, scope, limit, page))
    }

    /// Replaces the older settled counts with a `limit: 0` read below the cut `before`.
    pub fn set_older_settled_counts(&self, before: &str, page: &serde_json::Value) -> bool {
        self.shell
            .edit(|shell| shell.set_older_counts(before, page))
    }

    /// Follows a thread until every handle to it is dropped. Opening one twice shares it.
    pub fn open_thread(&self, thread_id: &str) -> OpenThread {
        let mut threads = lock(&self.threads);
        threads.retain(|_, open| open.strong_count() > 0);
        if let Some(open) = threads.get(thread_id).and_then(Weak::upgrade) {
            return OpenThread::from(open);
        }
        let open = OpenThread::start(
            &self.runtime,
            self.link.clone(),
            thread_id,
            Arc::clone(&self.on_change),
        );
        threads.insert(thread_id.to_owned(), open.downgrade());
        open
    }
}
