//! `layerProviderEventLoggers` of server.ts for a server without Node: what the agents' protocols
//! said, per thread in `<stateDir>/logs/provider`. The triage of a bug report reads it. What must
//! not be in it is left out by whoever writes an event, as beside Node.

use std::path::Path;
use std::sync::OnceLock;

use serde_json::Value;

use crate::provider::event_ndjson_logger::serialize_event::make_event_ndjson_log_store;
use crate::provider::event_ndjson_logger::{
    EventNdjsonLogStore, EventNdjsonLogStoreError, EventNdjsonLogStoreOptions, EventNdjsonLogger,
    EventNdjsonStream,
};
use crate::provider::provider_instance_registry::Scope;

static LOG: OnceLock<EventNdjsonLogger> = OnceLock::new();

/// Call it once this process owns the home. Without the folder the server goes on without this log.
/// What waits is written when `scope` closes.
pub async fn start(state_dir: &Path, scope: &Scope) {
    let store = match open(state_dir).await {
        Ok(store) => store,
        Err(error) => {
            tracing::warn!("{error}");
            return;
        }
    };
    let _ = LOG.set(store.logger(EventNdjsonStream::Native));
    scope
        .add_finalizer(move || async move { store.close().await })
        .await;
}

async fn open(state_dir: &Path) -> Result<EventNdjsonLogStore, EventNdjsonLogStoreError> {
    let path = state_dir.join("logs").join("provider").join("events.log");
    let options = EventNdjsonLogStoreOptions::default();
    make_event_ndjson_log_store(&path.to_string_lossy(), options).await
}

pub fn are_logged() -> bool {
    LOG.get().is_some()
}

pub async fn write(event: Value, thread_id: Option<String>) {
    if let Some(log) = LOG.get() {
        log.write(event, thread_id).await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn is_where_the_triage_looks() {
        let home = tempfile::tempdir().unwrap();
        let store = open(home.path()).await.unwrap();
        let log = store.logger(EventNdjsonStream::Native);
        let event = json!({ "provider": "grok" });
        log.write(event, Some("thread".to_owned())).await;
        store.close().await;
        let folder = home.path().join("logs").join("provider");
        let written = std::fs::read_to_string(folder.join("events.thread.log")).unwrap();
        assert!(
            written.ends_with("] NTIVE: {\"provider\":\"grok\"}\n"),
            "{written}"
        );
    }
}
