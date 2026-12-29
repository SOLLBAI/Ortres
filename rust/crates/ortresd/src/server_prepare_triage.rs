//! `server.prepareTriage` of `apps/server/src/ws.ts`: `TriageService.prepare`. It writes the
//! session's files and may start a clone of the source; the client starts the thread itself.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use ortres_protocol::Failure;
use ortres_store::payload_scalars::is_untrimmed;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::git_execute::GitRun;
use crate::methods::{HandBack, hand_back_because};
use crate::node_calls::NodeCalls;
use crate::source_control::server_source_control_host::git::HostGit;
use crate::triage_service::{
    self, ExecuteGitInput, GitExecuteFn, ServerConfig, ServerPrepareTriageInput, TriageService,
    TriageServiceHost,
};
use crate::triage_session::ServerDerivedPaths;

/// What the context file says about the server, which is Node: the agents run in it.
const HOST: &str = "triageHost";
const HOST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

static TRIAGE: OnceCell<TriageService> = OnceCell::const_new();

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeHost {
    base_dir: String,
    state_dir: String,
    db_path: String,
    settings_path: String,
    logs_dir: String,
    /// Only from a server without Node.
    server_log_path: Option<String>,
    provider_event_log_path: String,
    terminal_logs_dir: String,
    provider_status_cache_dir: String,
    secrets_dir: String,
    server_version: String,
    node_version: String,
    pid: u32,
}

fn read_input(payload: &Value) -> Option<ServerPrepareTriageInput> {
    let client = payload.get("client")?.as_object()?;
    // `TrimmedNonEmptyString`; text Node would trim is Node's.
    let is_kept = |key: &str| match client.get(key).map(Value::as_str) {
        None => true,
        Some(text) => text.is_some_and(|text| !text.is_empty() && is_untrimmed(text)),
    };
    let is_safe = |version: &Value| {
        version
            .as_i64()
            .is_some_and(|version| version.unsigned_abs() <= MAX_SAFE_INTEGER)
    };
    let is_valid = ["label", "os", "deviceModel", "browser", "appVersion"]
        .into_iter()
        .all(is_kept)
        && client.get("osMajorVersion").is_none_or(is_safe);
    is_valid
        .then(|| ServerPrepareTriageInput::deserialize(payload).ok())
        .flatten()
}

pub fn is_valid_input(payload: &Value) -> bool {
    read_input(payload).is_some()
}

fn execute_with(git: HostGit) -> GitExecuteFn {
    let git = Arc::new(git);
    Arc::new(move |input: ExecuteGitInput| {
        let git = Arc::clone(&git);
        async move {
            let mut run = GitRun::new(&input.operation, &input.cwd, input.args);
            run.env = input.env;
            run.timeout = input.timeout_ms.map(Duration::from_millis);
            git.run(run).await
        }
        .boxed()
    })
}

async fn make(node: &Arc<NodeCalls>, git: &str) -> Result<TriageService, Failure> {
    let unavailable = || hand_back_because(HandBack::NodeCall);
    let answer = node.call(HOST, json!({}), HOST_TIMEOUT).await;
    let host: NodeHost =
        serde_json::from_value(answer.map_err(|_| unavailable())?).map_err(|_| unavailable())?;
    let definitions = built_in_source_control_definitions()
        .map_err(|_| hand_back_because(HandBack::Unsupported))?;
    let config = ServerConfig {
        base_dir: host.base_dir,
        paths: ServerDerivedPaths {
            state_dir: host.state_dir,
            db_path: host.db_path,
            settings_path: host.settings_path,
            logs_dir: host.logs_dir,
            server_log_path: host.server_log_path,
            provider_event_log_path: host.provider_event_log_path,
            terminal_logs_dir: host.terminal_logs_dir,
            provider_status_cache_dir: host.provider_status_cache_dir,
            secrets_dir: host.secrets_dir,
        },
    };
    let services = TriageServiceHost {
        execute_git: execute_with(
            HostGit::new(git.to_owned(), Arc::new(definitions)).locked_by(Arc::clone(node)),
        ),
        server_version: host.server_version,
        node_version: host.node_version,
        pid: host.pid,
    };
    Ok(triage_service::layer(config, services).await)
}

/// `git` is the executable Node resolved.
pub async fn handler(
    node: &Arc<NodeCalls>,
    git: Option<&str>,
    payload: &Value,
) -> Result<Value, Failure> {
    let input = read_input(payload).ok_or_else(|| hand_back_because(HandBack::Gate))?;
    let git = git.ok_or_else(|| hand_back_because(HandBack::NoGit))?;
    let triage = TRIAGE.get_or_try_init(|| make(node, git)).await?;
    prepare(triage, &input, node.answers_here()).await
}

async fn prepare(
    triage: &TriageService,
    input: &ServerPrepareTriageInput,
    is_alone: bool,
) -> Result<Value, Failure> {
    let prepared = triage.prepare(input).await.map_err(|error| {
        // Files that could not be written: Node, if there is one, tries again.
        match serde_json::to_value(error) {
            Ok(error) if is_alone => Failure::Fail(error),
            _ => hand_back_because(HandBack::Io),
        }
    })?;
    serde_json::to_value(prepared).map_err(|error| Failure::Die(json!(error.to_string())))
}

#[cfg(test)]
#[path = "server_prepare_triage_tests.rs"]
mod tests;
