#![allow(dead_code)]
//! What `apps/server/src/orchestration-v2/NativeChildWorkQuery.ts` reads of Antigravity: the
//! instance's profile directory and `readAntigravityChildWork`.

use futures::future::BoxFuture;
use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::native_child_work_query::{
    AntigravityBatchLaunch, AntigravityChildWork, AntigravityChildWorkInput,
};
use serde_json::Value;

use super::complete::{
    BatchLaunch, ReadAntigravityChildWorkInput, SiblingBatch, read_antigravity_child_work,
};
use crate::antigravity_auth_support::resolve_antigravity_instance_directories;

pub struct NativeAntigravityChildWork {
    pub state_dir: String,
}

fn batch_launch(launch: AntigravityBatchLaunch) -> BatchLaunch {
    BatchLaunch {
        title: launch.title,
        prompt: launch.prompt,
    }
}

impl AntigravityChildWork for NativeAntigravityChildWork {
    fn resolve_antigravity_instance_directories(&self, instance_id: &str) -> String {
        resolve_antigravity_instance_directories(&self.state_dir, instance_id).profile
    }

    fn read_antigravity_child_work(
        &self,
        input: AntigravityChildWorkInput,
    ) -> BoxFuture<'_, Result<Vec<Value>, WriteCause>> {
        Box::pin(async move {
            let siblings = input.siblings.into_iter().map(|sibling| SiblingBatch {
                native_task_id: sibling.native_task_id,
                launch: batch_launch(sibling.launch),
            });
            let input = ReadAntigravityChildWorkInput {
                profile_directory: input.profile_directory,
                root_session_id: input.root_session_id,
                native_task_id: input.native_task_id,
                launch: batch_launch(input.launch),
                siblings: siblings.collect(),
            };
            let children = read_antigravity_child_work(&input).await?;
            let encoded: Result<Vec<Value>, _> =
                children.iter().map(serde_json::to_value).collect();
            Ok(encoded?)
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use ortres_orchestration::native_child_work_query::NativeChildWorkQuery;
    use ortres_orchestration::orchestrator::OrchestratorError;
    use ortres_orchestration::thread_management_inputs::ThreadRecordReads;
    use ortres_store::thread_records::records::ThreadRecords;
    use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::complete::tests::{
        CHILD, PROMPT, ROLE, ROOT, fill_profile, invoke_step, transcript_lines,
    };
    use super::*;

    const ROLLED_BACK: &str = "1a7f8b0c-3c55-4c1e-9a43-5d0e2b6f9c11";

    /// A permission-prompt batch in session ROOT, plus an older batch with no launch text in
    /// `older_run`. `root_thread_session` is where the root provider thread points now; a rollback
    /// moves it.
    fn records(older_run: &str, root_thread_session: &str) -> ThreadRecords {
        ThreadRecords {
            thread: json!({
                "id": "thread-child",
                "creationSource": "provider",
                "lineage": { "parentThreadId": "thread-parent", "relationshipToParent": "subagent" },
                "forkedFrom": { "type": "node", "nodeId": "subagent-new" },
            }),
            subagents: vec![
                json!({
                    "id": "subagent-new",
                    "childThreadId": "thread-child",
                    "driver": "antigravity",
                    "origin": "provider_native",
                    "providerInstanceId": "antigravity",
                    "runId": "run-root",
                    "nativeTaskRef": { "nativeId": "35bea692fa95447fbdae6333fec5515f" },
                    "title": ROLE,
                    "prompt": PROMPT,
                }),
                json!({
                    "id": "subagent-old",
                    "childThreadId": "thread-old",
                    "driver": "antigravity",
                    "origin": "provider_native",
                    "providerInstanceId": "antigravity",
                    "runId": older_run,
                    "nativeTaskRef": { "nativeId": "0ld" },
                    "title": "Antigravity subagent batch",
                    "prompt": "Running",
                }),
            ],
            runs: vec![
                json!({ "id": "run-root", "providerThreadId": "provider-root", "activeAttemptId": "attempt-root" }),
                json!({ "id": "run-root-earlier", "providerThreadId": "provider-root", "activeAttemptId": "attempt-root-earlier" }),
                json!({ "id": "run-other", "providerThreadId": "provider-other", "activeAttemptId": null }),
            ],
            attempts: vec![
                json!({ "id": "attempt-root", "nativeThreadId": ROOT }),
                json!({ "id": "attempt-root-earlier", "nativeThreadId": ROOT }),
            ],
            provider_threads: vec![
                json!({
                    "id": "provider-root",
                    "providerInstanceId": "antigravity",
                    "nativeThreadRef": { "nativeId": root_thread_session },
                }),
                json!({
                    "id": "provider-other",
                    "providerInstanceId": "antigravity",
                    "nativeThreadRef": { "nativeId": "00000000-0000-4000-8000-000000000000" },
                }),
            ],
            ..ThreadRecords::default()
        }
    }

    struct Threads(ThreadRecords);

    impl ThreadRecordReads for Threads {
        fn get_thread_records<'a>(
            &'a self,
            _thread_id: &'a str,
            _fields: &'a [ProjectionRecordField],
            _filter: ProjectionRecordFilter,
        ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
            Box::pin(async { Ok(self.0.clone()) })
        }
    }

    async fn read_children(
        state_dir: &str,
        older_run: &str,
        root_thread_session: &str,
    ) -> Vec<String> {
        let query = NativeChildWorkQuery::new(
            Arc::new(Threads(records(older_run, root_thread_session))),
            Arc::new(NativeAntigravityChildWork {
                state_dir: state_dir.to_owned(),
            }),
        );
        let answer = query.get_native_child_work("thread-child").await.unwrap();
        let children = answer["children"].as_array().unwrap();
        children
            .iter()
            .map(|child| child["conversationId"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn weighs_only_batches_from_the_same_agent_session() {
        let directory = tempfile::tempdir().unwrap();
        let state_dir = directory.path().to_str().unwrap();
        let profile = resolve_antigravity_instance_directories(state_dir, "antigravity").profile;
        fill_profile(
            Path::new(&profile),
            |log_uri: &str| vec![(2, 127, invoke_step("x", &[(ROLE, PROMPT)], &[log_uri]))],
            &transcript_lines(),
        );
        assert_eq!(read_children(state_dir, "run-other", ROOT).await, [CHILD]);
        // An earlier run in the same session may own the only record.
        assert!(
            read_children(state_dir, "run-root-earlier", ROOT)
                .await
                .is_empty()
        );
        // After a rollback, kept batches still read the session they ran in.
        assert_eq!(
            read_children(state_dir, "run-other", ROLLED_BACK).await,
            [CHILD]
        );
        assert!(
            read_children(state_dir, "run-root-earlier", ROLLED_BACK)
                .await
                .is_empty()
        );
    }
}
