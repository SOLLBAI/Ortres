#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::thread_management_service::ThreadManagementFailure;
use ortres_store::control_reads::ControlReadError;
use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_service::{
    ProjectOperation, ProjectOperationCause, ProjectOperationError, ProjectServiceError,
};

struct Promotions;

impl ScratchPromotions for Promotions {
    fn promote<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<PromotedScratchThread, ScratchThreadPromotionError>> {
        let refused = |reason: &str, cause: Option<WriteCause>| ScratchThreadPromotionError {
            reason: reason.to_owned(),
            cause,
        };
        let result = match thread_id {
            "own" => Ok(PromotedScratchThread {
                project_id: "project".to_owned(),
            }),
            "gone" => Err(refused("Thread not found.", None)),
            "unmade" => Err(refused(
                "Could not create the project.",
                Some(Box::new(ProjectServiceError::Operation(
                    ProjectOperationError {
                        operation: ProjectOperation::ReadProject,
                        project_id: None,
                        workspace_root: None,
                        cause: ProjectOperationCause::Message("disk full".to_owned()),
                    },
                ))),
            )),
            _ => Err(refused(
                "Could not move the thread.",
                Some(Box::new(ThreadManagementFailure::Orchestrator(
                    OrchestratorError::Projection {
                        thread_id: "thread".to_owned(),
                        cause: Some(Box::new(ControlReadError::thread_not_found("thread"))),
                    },
                ))),
            )),
        };
        std::future::ready(result).boxed()
    }
}

async fn refusal(thread_id: &str) -> Value {
    match create_from_thread(&Promotions, thread_id.to_owned()).await {
        Err(Failure::Fail(error)) => error,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn answers_the_new_project() {
    let thread = read_create_from_thread(&json!({ "threadId": " own " })).expect("thread");
    let answered = create_from_thread(&Promotions, thread).await;
    assert_eq!(
        answered.expect("project").to_string(),
        r#"{"projectId":"project"}"#
    );
    assert!(read_create_from_thread(&json!({})).is_none());
}

#[tokio::test]
async fn refuses_with_the_reason_and_what_caused_it() {
    assert_eq!(
        refusal("gone").await.to_string(),
        r#"{"_tag":"OrchestrationDispatchCommandError","message":"Thread not found.","cause":{"name":"ScratchThreadPromotionError","message":"Thread not found."}}"#
    );
    assert_eq!(
        refusal("unmade").await["cause"]["cause"].to_string(),
        r#"{"name":"ProjectOperationError","message":"Project operation 'read-project' failed.","cause":"disk full"}"#
    );
    assert_eq!(
        refusal("unmoved").await["cause"]["cause"].to_string(),
        r#"{"name":"OrchestratorProjectionError","message":"Failed to load orchestration projection for thread thread.","cause":{"name":"ProjectionStoreThreadNotFoundError","message":"No orchestration projection exists for thread thread."}}"#
    );
}
