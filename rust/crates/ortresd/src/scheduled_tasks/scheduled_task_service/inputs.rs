//! What the service calls in other services.

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::{
    OrchestratorError, user_facing_orchestrator_error_message,
};
use ortres_orchestration::thread_launch_service::{ThreadLaunchInput, ThreadLaunchService};
use ortres_orchestration::thread_management_service::{
    ProjectThread, ThreadManagementFailure, ThreadManagementSendInput, ThreadManagementService,
    ThreadManagementWaitInput,
};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::project::managed_project_folders::ManagedProjectFolders;
use crate::secrets::secret_requests::SecretRequests;

/// Why `sendToThread` failed. Only a thread that is not in the project is retried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendFailure {
    /// `ThreadManagementThreadNotFoundError`.
    ThreadNotFound(String),
    Failed(String),
}

/// `ThreadLaunchService` and `ThreadManagementService`. A failure is the message the task keeps
/// as its `lastRunError`.
pub trait ScheduledTaskThreads: Send + Sync {
    /// `launch`, answering the launched thread's id.
    fn launch(&self, input: ThreadLaunchInput) -> BoxFuture<'_, Result<String, String>>;

    /// `isNonGitProject`.
    fn is_non_git_project<'a>(&'a self, project_id: &'a str)
    -> BoxFuture<'a, Result<bool, String>>;

    /// `sendToThread`.
    fn send_to_thread(
        &self,
        input: ThreadManagementSendInput,
    ) -> BoxFuture<'_, Result<(), SendFailure>>;

    /// `getThreadShell`, in its encoded form.
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, String>>;

    /// `getThreadRecords`.
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>>;

    /// `getProjectThreadRecords`.
    fn get_project_thread_records<'a>(
        &'a self,
        project_id: &'a str,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>>;

    /// `waitForThread`, answering its `run`.
    fn wait_for_thread(
        &self,
        input: ThreadManagementWaitInput,
    ) -> BoxFuture<'_, Result<Option<Value>, String>>;
}

/// The two services as the input of this one.
pub struct ThreadServices {
    pub launches: ThreadLaunchService,
    pub management: ThreadManagementService,
}

/// Whether an error was made from a string, which alone Rust prints for `Debug` as that string.
fn is_text(error: &(dyn std::error::Error + Send + Sync)) -> bool {
    format!("{error:?}") == format!("{:?}", error.to_string())
}

/// A refusal the orchestrator words for people is shown as worded. TypeScript words only a cause
/// that is a string: a nested defect can contain private data.
pub(super) fn send_failure(failure: ThreadManagementFailure) -> SendFailure {
    if failure.tag() == "ThreadManagementThreadNotFoundError" {
        return SendFailure::ThreadNotFound(failure.to_string());
    }
    let worded = match &failure {
        ThreadManagementFailure::Orchestrator(error @ OrchestratorError::Dispatch { .. })
            if error.cause().is_some_and(|cause| is_text(cause.as_ref())) =>
        {
            user_facing_orchestrator_error_message(error)
        }
        _ => None,
    };
    SendFailure::Failed(worded.unwrap_or_else(|| failure.to_string()))
}

impl ScheduledTaskThreads for ThreadServices {
    fn launch(&self, input: ThreadLaunchInput) -> BoxFuture<'_, Result<String, String>> {
        async move {
            match self.launches.launch(input).await {
                Ok(launched) => Ok(launched.thread_id),
                Err(failure) => Err(failure.to_string()),
            }
        }
        .boxed()
    }

    fn is_non_git_project<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        self.launches.is_non_git_project(project_id).map(Ok).boxed()
    }

    fn send_to_thread(
        &self,
        input: ThreadManagementSendInput,
    ) -> BoxFuture<'_, Result<(), SendFailure>> {
        async move {
            self.management
                .send_to_thread(&input)
                .await
                .map(|_| ())
                .map_err(send_failure)
        }
        .boxed()
    }

    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, String>> {
        async move {
            self.management
                .get_thread_shell(thread_id)
                .await
                .map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        async move {
            self.management
                .get_thread_records(thread_id, fields, filter)
                .await
                .map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        project_id: &'a str,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        async move {
            let thread = ProjectThread {
                project_id,
                thread_id,
            };
            self.management
                .get_project_thread_records(thread, fields, filter)
                .await
                .map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn wait_for_thread(
        &self,
        input: ThreadManagementWaitInput,
    ) -> BoxFuture<'_, Result<Option<Value>, String>> {
        async move {
            self.management
                .wait_for_thread(&input)
                .await
                .map(|waited| waited.run)
                .map_err(|error| error.to_string())
        }
        .boxed()
    }
}

/// `ManagedProjectFolders`.
pub trait ScheduledTaskFolders: Send + Sync {
    fn is_scratch_project<'a>(&'a self, project_id: &'a str)
    -> BoxFuture<'a, Result<bool, String>>;
}

impl ScheduledTaskFolders for ManagedProjectFolders {
    fn is_scratch_project<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        ManagedProjectFolders::is_scratch_project(self, project_id)
            .map(Ok)
            .boxed()
    }
}

/// `SecretRequests.consume`. The answer is the secret; a failure is its message.
pub trait ScheduledTaskSecrets: Send + Sync {
    fn consume<'a>(
        &'a self,
        reference: &'a str,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>>;
}

impl ScheduledTaskSecrets for SecretRequests {
    fn consume<'a>(
        &'a self,
        reference: &'a str,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        let consumed =
            SecretRequests::consume(self, reference, project_id).map_err(|error| error.to_string());
        futures::future::ready(consumed).boxed()
    }
}
