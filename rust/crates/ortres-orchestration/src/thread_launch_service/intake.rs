//! `launch` as the message intake asks for it: with a `ThreadLaunchInput` in its contract JSON.

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::Value;

use super::prepare_run::field;
use super::{
    ThreadLaunchError, ThreadLaunchFailure, ThreadLaunchInitialMessage, ThreadLaunchInput,
    ThreadLaunchService, ThreadLaunchWorkspaceStrategy,
};
use crate::dispatch_mode_limit::{ProviderInteractionMode, RuntimeMode};
use crate::orchestrator::prelude::{list, text};
use crate::thread_management_service::ThreadManagementFailure;
use crate::thread_message_intake::{self, ThreadLaunches};

fn owned(record: &Value, key: &str) -> Option<String> {
    text(record, key).map(str::to_owned)
}

fn initial_message(message: &Value) -> Option<ThreadLaunchInitialMessage> {
    Some(ThreadLaunchInitialMessage {
        message_id: owned(message, "messageId"),
        scheduled_task_id: owned(message, "scheduledTaskId"),
        sender_thread_id: owned(message, "senderThreadId"),
        text: owned(message, "text")?,
        attachments: list(message, "attachments").to_vec(),
        context: field(message, "context"),
        output_schema: field(message, "outputSchema"),
    })
}

/// `None` for what is no `ThreadLaunchInput`. A mode that it does not know must not become one that
/// allows more.
fn launch_input(input: &Value) -> Option<ThreadLaunchInput> {
    use RuntimeMode::{ApprovalRequired, Auto, AutoAcceptEdits, FullAccess};
    let is_set = |key: &str| input.get(key).and_then(Value::as_bool) == Some(true);
    let runtime_mode = text(input, "runtimeMode")?;
    let mut runtime_modes = [ApprovalRequired, AutoAcceptEdits, Auto, FullAccess].into_iter();
    let interaction_mode = text(input, "interactionMode")?;
    let mut interaction_modes = [
        ProviderInteractionMode::Plan,
        ProviderInteractionMode::Default,
    ]
    .into_iter();
    let strategy = input.get("workspaceStrategy")?;
    Some(ThreadLaunchInput {
        command_id: owned(input, "commandId")?,
        thread_id: owned(input, "threadId"),
        reuse_existing_thread: is_set("reuseExistingThread"),
        project_id: owned(input, "projectId")?,
        title: owned(input, "title")?,
        generate_title: is_set("generateTitle"),
        title_renamed: is_set("titleRenamed"),
        model_selection: field(input, "modelSelection")?,
        runtime_mode: runtime_modes.find(|mode| mode.as_str() == runtime_mode)?,
        interaction_mode: interaction_modes.find(|mode| mode.as_str() == interaction_mode)?,
        workspace_strategy: ThreadLaunchWorkspaceStrategy::deserialize(strategy).ok()?,
        agent_profile_id: owned(input, "agentProfileId"),
        initial_message: match field(input, "initialMessage") {
            Some(message) => Some(initial_message(&message)?),
            None => None,
        },
        imported_native_thread: field(input, "importedNativeThread"),
        created_by: owned(input, "createdBy")?,
        creation_source: owned(input, "creationSource")?,
        link_origin: field(input, "linkOrigin"),
        delegated_from: field(input, "delegatedFrom"),
        workflow_run: field(input, "workflowRun"),
    })
}

/// A failure that nothing mapped may follow the commit of the message, so it must not read as one
/// that left no message behind.
fn refused(
    input: &Value,
    failure: ThreadLaunchFailure,
) -> thread_message_intake::ThreadLaunchFailure {
    use thread_message_intake::ThreadLaunchFailure as Refused;
    let unmapped = match failure {
        ThreadLaunchFailure::Launch(ThreadLaunchError {
            operation,
            command_id,
            project_id,
            thread_id,
            cause,
        }) => {
            return Refused::Launch {
                operation: operation.as_str(),
                command_id,
                project_id,
                thread_id,
                cause,
            };
        }
        ThreadLaunchFailure::Management(ThreadManagementFailure::Management(error))
            if error.tag() == "ThreadManagementProviderInstanceDisabledError" =>
        {
            return Refused::ProviderInstanceDisabled(error.into());
        }
        ThreadLaunchFailure::Management(error) => error,
    };
    Refused::Launch {
        operation: "update-thread",
        command_id: owned(input, "commandId").unwrap_or_default(),
        project_id: owned(input, "projectId").unwrap_or_default(),
        thread_id: owned(input, "threadId"),
        cause: unmapped.into(),
    }
}

impl ThreadLaunches for ThreadLaunchService {
    fn launch<'a>(
        &'a self,
        input: &'a Value,
    ) -> BoxFuture<
        'a,
        Result<
            thread_message_intake::ThreadLaunchResult,
            thread_message_intake::ThreadLaunchFailure,
        >,
    > {
        Box::pin(async move {
            let Some(request) = launch_input(input) else {
                return Err(thread_message_intake::ThreadLaunchFailure::Launch {
                    operation: "resolve-project",
                    command_id: owned(input, "commandId").unwrap_or_default(),
                    project_id: owned(input, "projectId").unwrap_or_default(),
                    thread_id: owned(input, "threadId"),
                    cause: "Invalid launch input.".into(),
                });
            };
            let launched = Self::launch(self, request).await;
            let launched = launched.map_err(|failure| refused(input, failure))?;
            Ok(thread_message_intake::ThreadLaunchResult {
                thread_id: launched.thread_id,
                projection: launched.projection,
                resumed: launched.resumed,
                sequence: launched.sequence,
            })
        })
    }
}
