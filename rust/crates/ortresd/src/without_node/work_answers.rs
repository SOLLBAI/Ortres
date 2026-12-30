//! What Node answers for the scheduled tasks, the clones, the linked environments and the team
//! workspace. What needs the threads stays unanswered until they run here, as while Node is
//! away: a due run then stays due, and a save or a clone fails before it writes anything.

use std::path::PathBuf;
use std::sync::Arc;

use futures::FutureExt as _;
use ortres_protocol::CauseReason;
use ortres_store::shell_snapshot::get_thread_shell_by_value;
use reqwest::Method;
use serde_json::{Value, json};

use super::work_workflows::WorkflowCode;
use super::{work_clones, work_team};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::cloud::config::{
    CLOUD_ENDPOINT_RUNTIME_CONFIG, RELAY_URL_SECRET, decode_runtime_config,
};
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpRequest};
use crate::node_calls::AnswerHere;
use crate::orchestrator_runtime::card_methods::secret_requests;
use crate::orchestrator_runtime::run::{self, RunningThreads};
use crate::owned_tables::OwnedTables;
use crate::peer::peer_mcp_client::probe_timeout;
use crate::project::project_clone_node;
use crate::scheduled_tasks::scheduled_task_service::relay_hook_base_url;
use crate::secrets::secret_host::SECRETS;

pub type Answer = Result<Value, Vec<CauseReason>>;

pub fn died(message: impl Into<String>) -> Vec<CauseReason> {
    vec![CauseReason::Die(json!(message.into()))]
}

pub fn text(payload: &Value, key: &str) -> Result<String, Vec<CauseReason>> {
    let text = payload[key].as_str().map(str::to_owned);
    text.ok_or_else(|| died(format!("The request has no {key}")))
}

pub struct Inputs {
    pub tables: Arc<OwnedTables>,
    pub secrets: Arc<ServerSecretStore>,
    pub secrets_dir: PathBuf,
    /// Fails with the code of Node's network stack.
    pub http: HttpClient,
    pub workflow_code: Arc<WorkflowCode>,
}

/// For [`crate::node_calls::NodeCalls::answer_here`].
pub fn answer_here(inputs: Inputs) -> AnswerHere {
    Box::new(move |tag, payload| {
        let input = || payload.clone();
        let threads = || run::running().ok();
        Some(match tag {
            "scheduledTaskReady" => {
                threads()?;
                std::future::ready(Ok(Value::Null)).boxed()
            }
            "scheduledTaskProjectFolder" => project_folder(threads()?, input()).boxed(),
            "scheduledTaskConsumeSecret" => {
                consume_secret(threads()?, inputs.secrets_dir.clone(), input()).boxed()
            }
            "scheduledTaskWebhookOrigin" => {
                let secrets = Arc::clone(&inputs.secrets);
                async move { Ok(webhook_origin(&secrets)) }.boxed()
            }
            "peerLinkProbeFailure" => probe_failure(Arc::clone(&inputs.http), input()).boxed(),
            "teamWorkflowWriteRefusal" => {
                write_refusal(Arc::clone(&inputs.tables), input()).boxed()
            }
            project_clone_node::CREATE => {
                let (threads, input) = (threads()?, input());
                async move { work_clones::clone_created(&threads.projects, &input).await }.boxed()
            }
            project_clone_node::DONE => {
                let (threads, input) = (threads()?, input());
                async move { work_clones::clone_done(&threads.projects, &input).await }.boxed()
            }
            _ => return inputs.workflow_code.answer(tag, payload),
        })
    })
}

async fn project_folder(threads: Arc<RunningThreads>, payload: Value) -> Answer {
    let project_id = text(&payload, "projectId")?;
    let folders = &threads.tools.managed_folders;
    Ok(json!({
        "scratch": folders.is_scratch_project(&project_id).await,
        "nonGit": threads.launches.launches.is_non_git_project(&project_id).await,
    }))
}

async fn consume_secret(
    threads: Arc<RunningThreads>,
    secrets_dir: PathBuf,
    payload: Value,
) -> Answer {
    let (reference, project_id) = (text(&payload, "ref")?, text(&payload, "projectId")?);
    let host = SECRETS.get().ok_or_else(|| died("There are no secrets"))?;
    let requests = secret_requests(&threads, host, &secrets_dir)
        .map_err(|_| died("The secrets could not be opened"))?;
    Ok(match requests.consume(&reference, &project_id) {
        Ok(secret) => json!({ "secret": secret }),
        Err(error) => json!({ "error": error.to_string() }),
    })
}

/// `layerScheduledTaskWebhookOrigin` of server.ts.
fn webhook_origin(secrets: &ServerSecretStore) -> Value {
    let read = |name| {
        let secret = secrets.get(name).ok().flatten()?;
        let text = String::from_utf8_lossy(&secret).into_owned();
        // As `TextDecoder` reads it.
        Some(match text.strip_prefix('\u{feff}') {
            Some(text) => text.to_owned(),
            None => text,
        })
    };
    let origin = || {
        let (relay_url, config) = (
            read(RELAY_URL_SECRET)?,
            read(CLOUD_ENDPOINT_RUNTIME_CONFIG)?,
        );
        let config = decode_runtime_config(&config)?;
        relay_hook_base_url(&relay_url, config["tunnelName"].as_str())
    };
    json!({ "relayHookBaseUrl": origin() })
}

/// The codes that `certificateErrorCode` of PeerLinks.ts knows.
fn is_certificate_code(code: &str) -> bool {
    [
        "CERT",
        "SELF_SIGNED",
        "UNABLE_TO_GET",
        "UNABLE_TO_VERIFY",
        "INVALID_CA",
        "INVALID_PURPOSE",
        "PATH_LENGTH_EXCEEDED",
        "HOSTNAME_MISMATCH",
    ]
    .iter()
    .any(|known| code.contains(known))
}

/// `probeFailure` of PeerLinks.ts for a connection that failed. `null` when there is no more to
/// say than that nothing answered.
pub async fn probe_failure(http: HttpClient, payload: Value) -> Answer {
    let origin = text(&payload, "origin")?;
    let sent = http(HttpRequest {
        method: Method::GET,
        url: format!("{origin}/.well-known/t3/environment"),
        headers: Vec::new(),
        body: None,
    });
    let limit = probe_timeout(&origin);
    let message = match tokio::time::timeout(limit, sent).await {
        Err(_) => format!(
            "{origin} did not answer within {} seconds.",
            limit.as_secs()
        ),
        Ok(Ok(_)) => return Ok(Value::Null),
        Ok(Err(code)) => {
            let is_code =
                |byte: u8| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_';
            if code.is_empty() || !code.bytes().all(is_code) {
                return Ok(Value::Null);
            }
            if is_certificate_code(&code) {
                format!("{origin} presented a certificate this machine rejected ({code}).")
            } else {
                format!("{origin} did not answer ({code}).")
            }
        }
    };
    Ok(json!({ "reason": "unreachable", "message": message }))
}

async fn write_refusal(tables: Arc<OwnedTables>, payload: Value) -> Answer {
    let (stored, next) = (text(&payload, "stored")?, text(&payload, "next")?);
    let shell_of = |thread_id: String| {
        let tables = Arc::clone(&tables);
        async move {
            let sql = tables.reader().await?;
            sql.read(|connection| get_thread_shell_by_value(connection, &thread_id))
                .await
                .flatten()
        }
    };
    let refusal = work_team::workflow_write_refusal(&stored, &next, shell_of);
    Ok(json!(refusal.await.map_err(died)?))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "work_answers_tests.rs"]
mod tests;
