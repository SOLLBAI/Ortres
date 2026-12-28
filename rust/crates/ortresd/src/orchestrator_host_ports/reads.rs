#![allow(dead_code)]

//! The host's functions that read one thing: the index of a thread's timeline, the branch behind a
//! ref, and when a usage limit ends.

use std::sync::Arc;
use std::time::Duration;

use ortres_orchestration::provider_event_ingestor::normalize::{
    ResolveBranchName, UsageLimitResetAt,
};
use ortres_orchestration::thread_find::{FindIndexRow, ReadIndex};
use ortres_store::control_reads::{ControlReadError, ReadCause};
use ortres_store::timeline_page::{VisibleIndexRead, read_visible_index};
use serde_json::{Value, json};

use crate::git_execute::GitFailure;
use crate::git_worktree_run::resolve_branch_base;
use crate::node_calls::NodeCalls;

const USAGE_LIMIT_RESET_AT: &str = "orchestrationUsageLimitResetAt";
/// Node may first read the hub again, for up to 5 s.
const RESET_TIMEOUT: Duration = Duration::from_secs(10);

/// `readTimelineIndex(threadId).visible`.
pub fn read_timeline_index() -> ReadIndex {
    Arc::new(|connection, thread_id| {
        let read = read_visible_index(connection, thread_id)
            .map_err(|cause| ControlReadError::read(thread_id, ReadCause::Sql(cause)))?;
        let rows = match read {
            VisibleIndexRead::Rows(rows) => rows,
            VisibleIndexRead::ThreadNotFound(id) => {
                return Err(ControlReadError::thread_not_found(&id));
            }
            VisibleIndexRead::ReadError(id) => {
                return Err(ControlReadError::read(&id, ReadCause::Rejected));
            }
            VisibleIndexRead::HandBack => {
                return Err(ControlReadError::read(thread_id, ReadCause::HandBack));
            }
        };
        let rows = rows.into_iter().map(|row| FindIndexRow {
            source_thread_id: row.source_thread_id,
            source_item_id: row.source_item_id,
            item_type: row.item_type,
            run_id: row.run_id,
        });
        Ok(rows.collect())
    })
}

/// `GitVcsDriver.resolveBranchName`. `git` is the executable.
pub fn resolve_branch_name(git: String) -> ResolveBranchName {
    Arc::new(move |cwd, ref_name| {
        let git = git.clone();
        Box::pin(async move {
            match resolve_branch_base(&git, &cwd, &ref_name).await {
                Ok(base) => Ok(base.map(|base| base.branch_name)),
                Err(GitFailure::Error(error)) => {
                    let detail = error["detail"].as_str();
                    Err(detail.unwrap_or("Git failed.").to_owned())
                }
                Err(GitFailure::HandBack) => Err("Git could not be started.".to_owned()),
            }
        })
    })
}

/// `UsageLimitResetFallback.resetAt`. Only Node polls the hubs that know it.
pub fn usage_limit_reset_at(node: Arc<NodeCalls>) -> UsageLimitResetAt {
    Arc::new(move |driver, endpoint, model| {
        let node = Arc::clone(&node);
        let asked = json!({ "driver": driver, "endpoint": endpoint, "model": model });
        Box::pin(async move {
            match node.call(USAGE_LIMIT_RESET_AT, asked, RESET_TIMEOUT).await {
                Ok(Value::String(reset_at)) => Some(reset_at),
                _ => None,
            }
        })
    })
}

#[cfg(test)]
#[path = "reads_tests.rs"]
mod tests;
