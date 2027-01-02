//! Port of `apps/server/src/mcp/toolkits/attachment/handlers.ts`.
//!
//! Who prepared a pending upload is remembered in this process. An upload prepared by Node, which
//! answers the arguments this port does not read, is unknown here, so its discard goes to Node.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::attachment_claims::{ChatAttachment, attachment_is_pending_upload};
use ortres_orchestration::thread_management_service::{
    ProjectThread, ThreadManagementError, ThreadManagementFailure, ThreadManagementSendInput,
    ThreadManagementSendMode, ThreadManagementSendResult, ThreadManagementService,
};
use ortres_orchestration::thread_message_intake::ThreadMessageIntakeError;
use ortres_shared::js_text::js_trim;
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde::Deserialize as _;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::assets::attachment_upload::{ATTACHMENT_UPLOAD_URL_TTL_MS, delete_pending_attachment};
use crate::db::Store;
use crate::mcp::mcp_invocation_context::McpInvocationScope;
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::orchestrator_mcp_service::{
    OrchestratorMcpError, stable_command_id, thread_management_error,
};
use crate::mcp::teammate_send::{TeamWorkspaceState, teammate_send_refusal};
use crate::mcp::thread_access::{new_command_id, read_thread, unavailable};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::mcp::toolkits::thread::handlers::{
    Arguments, Stop, detached, failed, id, refused, text,
};
use crate::mcp_attachment_input::McpAttachmentInput;
use crate::orchestrator_runtime::run::RunningThreads;

/// `ThreadMessageIntake.sendToThread`.
pub trait AttachmentSends: Send + Sync {
    fn send_to_thread<'a>(
        &'a self,
        input: &'a ThreadManagementSendInput,
    ) -> BoxFuture<'a, Result<ThreadManagementSendResult, ThreadMessageIntakeError>>;
}

impl AttachmentSends for RunningThreads {
    fn send_to_thread<'a>(
        &'a self,
        input: &'a ThreadManagementSendInput,
    ) -> BoxFuture<'a, Result<ThreadManagementSendResult, ThreadMessageIntakeError>> {
        self.files.intake.send_to_thread(input).boxed()
    }
}

/// `TeamWorkspaceService.get` from the database.
struct StoredTeams(Arc<Store>);

impl TeamWorkspaceState for StoredTeams {
    fn get<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Box<dyn std::error::Error + Send + Sync>>> {
        let store = Arc::clone(&self.0);
        let input = json!({ "projectId": project_id });
        async move {
            let read = tokio::task::spawn_blocking(move || {
                let database = store.open_separate()?;
                crate::team_workspace::answer(&database.into_connection(), &input)
            })
            .await?;
            let workspace = read.ok_or("the team workspace could not be read")?;
            Ok(workspace["state"].as_str().map(str::to_owned))
        }
        .boxed()
    }
}

/// The services the tools of this toolkit use.
#[derive(Clone)]
pub struct AttachmentTools {
    pub threads: Arc<ThreadManagementService>,
    pub intake: Arc<dyn AttachmentSends>,
    pub teams: Arc<dyn TeamWorkspaceState>,
    /// `ServerConfig.attachmentsDir` is `attachments` under it.
    pub state_dir: PathBuf,
    pub secrets_dir: PathBuf,
}

/// The caller that prepared a pending upload, and when.
struct Upload {
    owner: String,
    issued_at: i64,
}

static UPLOADS: LazyLock<Mutex<HashMap<String, Upload>>> = LazyLock::new(Mutex::default);

/// One call per command id: claims happen before dispatch takes the thread lock, so only the first
/// call may touch the pending files.
static SEND_LOCKS: LazyLock<KeyedLock<String>> = LazyLock::new(|| keyed_lock::make());

/// The 24-hour sweep starts at upload completion, possibly one upload-URL lifetime after issue.
const UPLOAD_OWNER_TTL_MS: i64 = 24 * 60 * 60 * 1000 + ATTACHMENT_UPLOAD_URL_TTL_MS as i64;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    const TOOLS: [(&str, ToolHandler); 3] = [
        ("t3_attachment_prepare_upload", |call| {
            answer(call, "t3_attachment_prepare_upload")
        }),
        ("t3_attachment_discard", |call| {
            answer(call, "t3_attachment_discard")
        }),
        ("t3_thread_send_attachments", |call| {
            answer(call, "t3_thread_send_attachments")
        }),
    ];
    TOOLS
        .into_iter()
        .find_map(|(name, handler)| (name == tool).then_some(handler))
}

fn answer(call: ToolCall, tool: &'static str) -> BoxFuture<'static, ToolOutcome> {
    async move {
        let (Some(running), Some(store), Some(secrets_dir)) = (
            call.host.threads(),
            call.host.services.store.clone(),
            call.host.services.secrets_dir.clone(),
        ) else {
            return ToolOutcome::DeferredTool;
        };
        let services = AttachmentTools {
            threads: Arc::clone(&running.runtime.threads),
            intake: running,
            teams: Arc::new(StoredTeams(store)),
            state_dir: PathBuf::from(&call.host.state_dir),
            secrets_dir,
        };
        run(services, tool, call.scope, call.arguments).await
    }
    .boxed()
}

enum Input {
    Prepare {
        upload: Value,
    },
    Discard {
        attachment_id: String,
    },
    Send {
        thread_id: Option<String>,
        client_request_id: Option<String>,
        message: Option<String>,
        attachments: Vec<Value>,
    },
}

/// `McpAttachmentInput`, as the decoded value.
fn attachment(value: &Value) -> Option<Value> {
    Some(match McpAttachmentInput::try_from(value).ok()? {
        McpAttachmentInput::Image {
            id,
            name,
            mime_type,
            size_bytes,
        } => json!({
            "type": "image",
            "id": id,
            "name": name,
            "mimeType": mime_type,
            "sizeBytes": size_bytes,
        }),
        McpAttachmentInput::File {
            id,
            name,
            mime_type,
            size_bytes,
            source,
        } => {
            let mut file = json!({
                "type": "file",
                "id": id,
                "name": name,
                "mimeType": mime_type,
                "sizeBytes": size_bytes,
            });
            if let Some(source) = source {
                file["source"] = json!({ "_tag": source._tag });
            }
            file
        }
    })
}

/// `ChatAttachmentId`.
fn attachment_id(value: &Value) -> Option<String> {
    id(value).filter(|id| {
        id.len() <= 128
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

fn decode(tool: &str, arguments: &Arguments<'_>) -> Option<Input> {
    let declared: &[&str] = match tool {
        "t3_attachment_prepare_upload" => &["upload"],
        "t3_attachment_discard" => &["attachmentId"],
        "t3_thread_send_attachments" => &["threadId", "clientRequestId", "message", "attachments"],
        _ => return None,
    };
    if arguments
        .0
        .keys()
        .any(|key| !declared.contains(&key.as_str()))
    {
        return None;
    }
    Some(match tool {
        "t3_attachment_prepare_upload" => Input::Prepare {
            upload: arguments.required("upload", |upload| {
                upload.is_object().then(|| upload.clone())
            })?,
        },
        "t3_attachment_discard" => Input::Discard {
            attachment_id: arguments.required("attachmentId", attachment_id)?,
        },
        _ => Input::Send {
            thread_id: arguments.optional("threadId", id)?,
            client_request_id: arguments.optional("clientRequestId", |value| {
                let text = js_trim(value.as_str()?);
                (!text.is_empty() && text.encode_utf16().count() <= 256).then(|| text.to_owned())
            })?,
            message: arguments.optional("message", text(120_000))?,
            attachments: arguments.required("attachments", |value| {
                let items = value.as_array()?;
                if !(1..=8).contains(&items.len()) {
                    return None;
                }
                items.iter().map(attachment).collect::<Option<Vec<_>>>()
            })?,
        },
    })
}

/// One call of one tool.
pub(crate) async fn run(
    services: AttachmentTools,
    tool: &'static str,
    scope: Arc<McpInvocationScope>,
    arguments: Map<String, Value>,
) -> ToolOutcome {
    let Some(input) = decode(tool, &Arguments(&arguments)) else {
        return ToolOutcome::DeferredTool;
    };
    // Every tool here writes, so it ends even when its caller goes away.
    detached(async move {
        let outcome = handle(&services, &scope, input).await;
        outcome.map_or_else(Into::into, ToolOutcome::Success)
    })
    .await
}

type Answer = Result<Value, Stop>;

/// `uploadOwner`.
fn upload_owner(scope: &McpInvocationScope) -> &str {
    scope
        .thread
        .as_ref()
        .map_or(&scope.request_namespace, |thread| &thread.thread_id)
}

async fn handle(services: &AttachmentTools, scope: &McpInvocationScope, input: Input) -> Answer {
    let threads = services.threads.as_ref();
    let named = match &input {
        Input::Send { thread_id, .. } => [thread_id.as_deref()],
        _ => [None],
    };
    let access = match &input {
        Input::Send { .. } => Access::WritesThreads { threads: &named },
        _ => Access::Writes {
            linked_callers_allowed: true,
        },
    };
    let checked = check_here(&access, scope, threads).await?;
    match input {
        Input::Prepare { upload } => prepare(services, scope, upload).await,
        Input::Discard { attachment_id } => discard(services, scope, &attachment_id).await,
        Input::Send {
            thread_id,
            client_request_id,
            message,
            attachments,
        } => {
            let sent = checked
                .limited(send(
                    services,
                    scope,
                    thread_id.as_deref(),
                    client_request_id.as_deref(),
                    message,
                    attachments,
                ))
                .await;
            sent.map_err(|error| match error {
                Stop::DeferredTool => Stop::DeferredTool,
                error => checked.escalation_denied().map_or(error, Into::into),
            })
        }
    }
}

async fn prepare(services: &AttachmentTools, scope: &McpInvocationScope, upload: Value) -> Answer {
    // Nothing is written yet: the URL carries signed claims.
    let issued = crate::attachments_create_upload_url::answer(
        upload,
        services.state_dir.clone(),
        services.secrets_dir.clone(),
    )
    .await;
    let mut result = issued.map_err(|_| Stop::DeferredTool)?;
    let id = result["attachmentId"]
        .as_str()
        .ok_or(Stop::DeferredTool)?
        .to_owned();
    let now = crate::owned_tables::now_millis();
    {
        let mut uploads = UPLOADS.lock().unwrap_or_else(PoisonError::into_inner);
        uploads.retain(|_, upload| now - upload.issued_at <= UPLOAD_OWNER_TTL_MS);
        let owner = upload_owner(scope).to_owned();
        uploads.insert(
            id,
            Upload {
                owner,
                issued_at: now,
            },
        );
    }
    if let (Some(origin), Some(relative)) = (&scope.origin, result["relativeUrl"].as_str()) {
        result["uploadUrl"] = json!(format!("{origin}{relative}"));
    }
    Ok(result)
}

async fn discard(
    services: &AttachmentTools,
    scope: &McpInvocationScope,
    attachment_id: &str,
) -> Answer {
    {
        let uploads = UPLOADS.lock().unwrap_or_else(PoisonError::into_inner);
        let upload = uploads.get(attachment_id);
        if upload.is_none_or(|upload| upload.owner != upload_owner(scope)) {
            return Err(refused(
                "invalid_request",
                "Only the caller that prepared a pending upload can discard it.",
            ));
        }
    }
    let attachments_dir = attachments_dir(&services.state_dir);
    delete_pending_attachment(attachment_id, &attachments_dir).await;
    let mut uploads = UPLOADS.lock().unwrap_or_else(PoisonError::into_inner);
    uploads.remove(attachment_id);
    Ok(json!({}))
}

fn attachments_dir(state_dir: &Path) -> String {
    state_dir.join("attachments").to_string_lossy().into_owned()
}

/// `resolveAttachmentReferences`: a pending upload is taken as named, anything else only as the
/// thread already holds it.
fn resolve_references(requested: Vec<Value>, stored: &[Value]) -> Result<Vec<Value>, Stop> {
    let owned: HashMap<&str, &Value> = stored
        .iter()
        .filter_map(|message| message["attachments"].as_array())
        .flatten()
        .filter_map(|attachment| Some((attachment["id"].as_str()?, attachment)))
        .collect();
    requested
        .into_iter()
        .map(|attachment| {
            let pending = ChatAttachment::deserialize(&attachment)
                .is_ok_and(|attachment| attachment_is_pending_upload(&attachment));
            if pending {
                return Ok(attachment);
            }
            let stored = attachment["id"].as_str().and_then(|id| owned.get(id));
            stored.map(|&stored| stored.clone()).ok_or_else(|| {
                refused(
                    "invalid_request",
                    "Attachments must be pending uploads or already belong to the target thread.",
                )
            })
        })
        .collect()
}

/// `stableStringify`: the same JSON with record keys sorted, so a retried request hashes the same.
fn stable_stringify(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let fields: Vec<String> = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        Value::String(key.clone()),
                        stable_stringify(map.get(key.as_str()).unwrap_or(&Value::Null))
                    )
                })
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(stable_stringify)
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => other.to_string(),
    }
}

/// `attachmentSendIds`: a key names one command, and its request hashes into its message id before
/// claims replace the upload ids.
fn attachment_send_ids(
    scope: &McpInvocationScope,
    thread_id: &str,
    client_request_id: Option<&str>,
    message: Option<&str>,
    attachments: &[Value],
) -> (String, String) {
    let Some(client_request_id) = client_request_id else {
        let command_id = new_command_id();
        return (command_id.clone(), command_id);
    };
    let command_id = stable_command_id(scope, client_request_id, "thread-send-attachments", None);
    let request = json!([
        command_id.as_str(),
        thread_id,
        message.unwrap_or_default(),
        attachments
    ]);
    let digest = Sha256::digest(stable_stringify(&request));
    (
        command_id,
        format!("message:mcp:attachments:{}", hex::encode(digest)),
    )
}

fn attachment_send_conflict() -> Stop {
    refused(
        "invalid_request",
        "This clientRequestId was already used for another send. Use a new key for a new message.",
    )
}

fn management_error_stop(error: &ThreadManagementError) -> Stop {
    match thread_management_error(error) {
        OrchestratorMcpError::Failure(failure) => failure.into(),
        OrchestratorMcpError::Defect(cause) => {
            tracing::error!(%cause, "an MCP tool could not read a sent message");
            Stop::Defect
        }
        OrchestratorMcpError::DeferredTool => unavailable().into(),
    }
}

/// `replaySend`: the run of the message an earlier accepted send with this command id wrote, or
/// `None` when there is no receipt yet. A receipt without that message is a different request.
async fn replayed_run(
    services: &AttachmentTools,
    input: &ThreadManagementSendInput,
) -> Result<Option<Value>, Stop> {
    let threads = services.threads.as_ref();
    if !threads.has_receipt(&input.command_id).await {
        return Ok(None);
    }
    let target = ProjectThread {
        project_id: &input.project_id,
        thread_id: &input.thread_id,
    };
    let messages = threads
        .get_project_thread_records(
            target,
            &[ProjectionRecordField::Messages],
            ProjectionRecordFilter {
                message_ids: Some(vec![input.message_id.clone()]),
                ..Default::default()
            },
        )
        .await
        .map_err(|error| management_error_stop(&error))?;
    let run_id = messages
        .messages
        .iter()
        .find(|message| message["id"].as_str() == Some(input.message_id.as_str()))
        .and_then(|message| message["runId"].as_str())
        .map(str::to_owned);
    let Some(run_id) = run_id else {
        return Err(attachment_send_conflict());
    };
    let runs = threads
        .get_project_thread_records(
            target,
            &[ProjectionRecordField::Runs],
            ProjectionRecordFilter {
                run_ids: Some(vec![run_id.clone()]),
                ..Default::default()
            },
        )
        .await
        .map_err(|error| management_error_stop(&error))?;
    runs.runs
        .into_iter()
        .find(|run| run["id"].as_str() == Some(run_id.as_str()))
        .map(Some)
        .ok_or_else(attachment_send_conflict)
}

async fn resolve_and_send(
    services: &AttachmentTools,
    input: &mut ThreadManagementSendInput,
    attachments: Vec<Value>,
    stored: &[Value],
) -> Result<ThreadManagementSendResult, Stop> {
    input.attachments = resolve_references(attachments, stored)?;
    let sent = services.intake.send_to_thread(input).await;
    sent.map_err(|error| send_failure(&error))
}

fn send_response(thread_id: &str, message_id: &str, run: &Value) -> Value {
    json!({
        "threadId": thread_id,
        "messageId": message_id,
        "runId": run["id"],
        "status": run["status"],
    })
}

async fn send(
    services: &AttachmentTools,
    scope: &McpInvocationScope,
    thread_id: Option<&str>,
    client_request_id: Option<&str>,
    message: Option<String>,
    attachments: Vec<Value>,
) -> Answer {
    let threads = services.threads.as_ref();
    let fields = [ProjectionRecordField::Messages];
    let filter = ProjectionRecordFilter::default();
    let (caller, records) = read_thread(scope, threads, thread_id, &fields, filter).await?;
    let thread = &records.thread;
    let target = thread["id"].as_str().ok_or_else(unavailable)?;
    let teams = Some(services.teams.as_ref());
    let refusal = teammate_send_refusal(scope, threads, teams, target).await;
    if let Some(refusal) = refusal.map_err(|_| Stop::DeferredTool)? {
        return Err(refused("invalid_request", refusal));
    }
    if !thread["archivedAt"].is_null() {
        return Err(refused(
            "invalid_request",
            "Unarchive the target thread before sending attachments.",
        ));
    }
    let project_id = thread["projectId"]
        .as_str()
        .ok_or_else(unavailable)?
        .to_owned();
    let sender_thread_id = caller
        .shell
        .as_ref()
        .and_then(|shell| shell["id"].as_str().map(str::to_owned));
    let (command_id, message_id) = attachment_send_ids(
        scope,
        target,
        client_request_id,
        message.as_deref(),
        &attachments,
    );
    let mut input = ThreadManagementSendInput {
        project_id,
        thread_id: target.to_owned(),
        message_id: message_id.clone(),
        command_id: command_id.clone(),
        scheduled_task_id: None,
        sender_thread_id,
        linked_sender: None,
        text: message.unwrap_or_default(),
        attachments: Vec::new(),
        model_selection: None,
        mode: ThreadManagementSendMode::Auto,
        fresh_context: false,
        output_schema: None,
        created_by: "agent".to_owned(),
        creation_source: "mcp".to_owned(),
    };
    if client_request_id.is_some() {
        // Claims happen before dispatch takes the thread lock; a retry must stay away from the
        // first message's files.
        let _guard = SEND_LOCKS.lock(command_id).await;
        if let Some(run) = replayed_run(services, &input).await? {
            return Ok(send_response(target, &message_id, &run));
        }
        let sent = resolve_and_send(services, &mut input, attachments, &records.messages).await?;
        return Ok(send_response(target, &message_id, &sent.run));
    }
    let sent = resolve_and_send(services, &mut input, attachments, &records.messages).await?;
    Ok(send_response(target, &message_id, &sent.run))
}

fn send_failure(error: &ThreadMessageIntakeError) -> Stop {
    match error {
        ThreadMessageIntakeError::Claim(claim) => refused("orchestration_error", claim.to_string()),
        ThreadMessageIntakeError::Dispatch(ThreadManagementFailure::Management(error)) => {
            match thread_management_error(error) {
                OrchestratorMcpError::Failure(failure) => failure.into(),
                OrchestratorMcpError::Defect(cause) => {
                    tracing::error!(%cause, "an MCP tool could not send to a thread");
                    Stop::Defect
                }
                OrchestratorMcpError::DeferredTool => unavailable().into(),
            }
        }
        ThreadMessageIntakeError::Dispatch(error) => failed(error),
        ThreadMessageIntakeError::MissingScope(_) | ThreadMessageIntakeError::Launch(_) => {
            tracing::error!(%error, "an MCP tool could not send to a thread");
            unavailable().into()
        }
    }
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
