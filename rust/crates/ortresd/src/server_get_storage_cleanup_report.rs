#![allow(dead_code)]

//! `server.getStorageCleanupReport` of `apps/server/src/ws.ts`: `StorageCleanup.reports`, the last
//! sweep's report and then every one that is set.

use futures::{StreamExt as _, stream};
use ortres_protocol::Failure;
use ortres_protocol::server::ChunkStream;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::storage_cleanup::Report;
use crate::storage_cleanup::service::StorageCleanup;

pub fn is_valid_input(payload: &Value) -> bool {
    payload.is_object()
}

pub fn subscribe(cleanup: &StorageCleanup) -> ChunkStream {
    changes(cleanup.reports())
}

/// `StorageCleanupReport` as Node sends it: `bytesFreed` comes last, as in the schema.
pub(crate) fn encode_report(report: &Report) -> Result<Value, serde_json::Error> {
    let mut value = serde_json::to_value(report)?;
    if let Some(object) = value.as_object_mut()
        && let Some(bytes_freed) = object.swap_remove("bytesFreed")
    {
        object.insert("bytesFreed".to_owned(), bytes_freed);
    }
    Ok(value)
}

/// `SubscriptionRef.changes`: the current value first, then each set, also of an equal value.
fn changes(receiver: watch::Receiver<Option<Report>>) -> ChunkStream {
    stream::unfold((receiver, true), |(mut receiver, first)| async move {
        if !first {
            receiver.changed().await.ok()?;
        }
        // The borrow guard ends with this statement, so the future stays `Send`.
        let encoded = receiver
            .borrow_and_update()
            .as_ref()
            .map(encode_report)
            .transpose();
        let item = match encoded {
            Ok(value) => Ok(vec![value.unwrap_or(Value::Null)]),
            Err(_) => Err(Failure::Die(json!(
                "Failed to encode response for RPC \"server.getStorageCleanupReport\""
            ))),
        };
        Some((item, (receiver, false)))
    })
    .boxed()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use futures::FutureExt as _;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::storage_cleanup::{Counts, ReportEntry, Trigger};

    /// The report of the recorded manual run.
    fn report() -> Report {
        let entry = |path: &str, reason: &str| ReportEntry {
            reason: reason.to_owned(),
            bytes: Some(4096),
            ..ReportEntry::worktree(Some(path.to_owned()))
        };
        Report {
            trigger: Trigger::Manual,
            started_at: "2026-12-27T05:02:31.642Z".to_owned(),
            finished_at: "2026-12-27T05:02:31.673Z".to_owned(),
            entries: vec![
                entry(
                    "<base>/worktrees/repo/leftover-branch",
                    "No thread uses this folder, and it isn't a git worktree",
                ),
                entry("<base>/scratch/old-folder", "No thread uses this folder"),
            ],
            counts: Counts {
                removed: 0,
                kept: 2,
                failed: 0,
            },
            bytes_freed: 0,
            omitted_count: 0,
        }
    }

    #[test]
    fn validates_object_payloads_only() {
        assert!(is_valid_input(&json!({})));
        assert!(is_valid_input(&json!({ "anything": 1 })));
        for payload in [json!(null), json!([]), json!("x"), json!(1), json!(true)] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
    }

    /// Text is compared, so that the null keys and the key order count.
    #[test]
    fn encodes_a_report_as_node_recorded_it() {
        let golden =
            include_str!("../../../fixtures/golden/server.getStorageCleanupReport/node.ndjson");
        let after: Value = golden
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|line| line["name"] == "report-after-a-run")
            .unwrap();
        assert_eq!(
            encode_report(&report()).unwrap().to_string(),
            after["exit"]["ok"]["chunks"][0].to_string()
        );
    }

    #[test]
    fn sends_the_current_value_and_then_every_set() {
        let (sender, receiver) = watch::channel(None);
        let mut stream = changes(receiver);
        let mut next = || {
            stream
                .next()
                .now_or_never()
                .map(|item| item.unwrap().unwrap())
        };
        assert_eq!(next(), Some(vec![Value::Null]));
        assert_eq!(next(), None);
        let encoded = encode_report(&report()).unwrap();
        for _ in 0..2 {
            sender.send_replace(Some(report()));
            assert_eq!(next(), Some(vec![encoded.clone()]));
            assert_eq!(next(), None);
        }
    }
}
