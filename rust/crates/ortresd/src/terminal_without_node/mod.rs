//! What ortresd asks of Node about terminals, previews and devices, answered by ortresd itself on
//! a server that runs without Node.

mod devices;
mod provider_environment;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::CauseReason;
use ortres_provider::provider_failure::encode_uri_component;
use serde_json::{Value, json};

pub use self::devices::Devices;
use crate::device::device_service::live::{READ_SECRETS, UPDATE_SETTINGS};
use crate::git_without_node::ReadSettings;
use crate::node_calls::{AnswerHere, NodeCalls};
use crate::orchestrator_runtime::run::{made_services, running};
use crate::preview::own_server_browser;
use crate::terminal_launch::{PORTS, PROVIDER_ENVIRONMENT, RESTORE_WORKTREE};
use crate::terminal_native_pty::NativePty;
use crate::terminal_rpc::{PREPARE_LAUNCH, TERMINALS};
use crate::workspace::restore_missing_worktree::TerminalLaunchRecovery;
use crate::workspace::workspace_lease::with_workspace_lease;
use crate::workspace_paths::path_resolve;

/// A failure is a defect to whoever asks. It never holds a value of the settings.
type Answer = Result<Value, String>;

const INCOGNITO_PROFILE: &str = "incognito";

/// Starts the terminals of this process, as Node does before it takes any request.
pub fn start_terminals(node: &Arc<NodeCalls>, base_dir: &Path) -> Result<(), String> {
    let folder = |parts: &[&str]| {
        let path = parts
            .iter()
            .fold(base_dir.to_owned(), |path, part| path.join(part));
        path.to_string_lossy().into_owned()
    };
    let folders = json!({
        "logsDir": folder(&["userdata", "logs", "terminals"]),
        "managedBinaryCacheDir": folder(&["caches"]),
        "managedBinaryToolsDir": folder(&["tools"]),
    });
    let started = TERMINALS.start(node, Some(Arc::new(NativePty)), &folders);
    started
        .map(drop)
        .map_err(|failure| format!("the terminals did not start: {failure:?}"))
}

fn text<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    let text = input[key].as_str();
    text.ok_or_else(|| format!("Expected {key}"))
}

/// A launch in the worktree of its thread. Without running threads there is none to restore.
async fn launch(input: &Value) -> Result<Option<TerminalLaunchRecovery>, String> {
    let thread_id = text(input, "threadId")?;
    let Ok(threads) = running() else {
        return Ok(None);
    };
    let launches = &threads.terminal_launches;
    Ok(launches.prepare(thread_id, input["cwd"].as_str()).await)
}

async fn prepare_launch(input: Value) -> Answer {
    let launch = launch(&input).await?;
    Ok(launch.map_or(
        Value::Null,
        |launch| json!({ "worktreePath": launch.worktree_path }),
    ))
}

async fn restore_worktree(input: Value) -> Answer {
    let Some(launch) = launch(&input).await? else {
        return Ok(json!(false));
    };
    let worktree = path_resolve(&[&launch.worktree_path]);
    let restored = with_workspace_lease(&worktree, launch.recover()).await;
    Ok(json!(restored))
}

fn ports(input: &Value) -> Answer {
    let (thread_id, terminal_id) = (text(input, "threadId")?, text(input, "terminalId")?);
    let services = made_services().ok_or_else(|| "No port scanner runs yet".to_owned())?;
    match input["processIds"].as_array() {
        Some(ids) => {
            let ids: Vec<u64> = ids.iter().filter_map(Value::as_u64).collect();
            (services.ports).register_terminal_processes(thread_id, terminal_id, &ids);
        }
        None => services.ports.unregister_terminal(thread_id, terminal_id),
    }
    Ok(Value::Null)
}

fn not_cleared(profile_id: &str, message: &str) -> Value {
    json!({
        "error": {
            "_tag": "PreviewClearProfileError",
            "profileId": profile_id,
            "cause": { "name": "Error", "message": message },
        },
    })
}

/// `ServerBrowser.clearProfile`.
async fn clear_profile(state_dir: PathBuf, input: Value) -> Answer {
    let profile_id = text(&input, "profileId")?;
    if let Some(browser) = own_server_browser::running_in(&state_dir) {
        let cleared = browser.clear_profile(profile_id).await;
        return Ok(cleared.map_or_else(
            |error| not_cleared(profile_id, &error.cause.to_string()),
            |()| json!({}),
        ));
    }
    let profiles_dir = state_dir.join("server-browser").join("profiles");
    if profile_id == INCOGNITO_PROFILE {
        return Ok(json!({}));
    }
    let mut folder = encode_uri_component(profile_id);
    if profile_id == "." || profile_id == ".." {
        folder = folder.replace('.', "%2E");
    }
    if folder.is_empty() {
        return Err("Expected profileId".to_owned());
    }
    let folder = profiles_dir.join(folder);
    let removed = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(folder)).await;
    let removed = removed.map_err(|error| error.to_string())?;
    Ok(match removed {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            not_cleared(profile_id, &error.to_string())
        }
        _ => json!({}),
    })
}

pub struct Inputs {
    pub settings: ReadSettings,
    pub devices: Arc<Devices>,
    /// `ServerConfig.stateDir`.
    pub state_dir: PathBuf,
}

/// For [`crate::node_calls::NodeCalls::answer_here`].
pub fn answer_here(inputs: Inputs) -> AnswerHere {
    Box::new(move |tag, payload| {
        let input = payload.clone();
        let answer: BoxFuture<'static, Answer> = match tag {
            PREPARE_LAUNCH => prepare_launch(input).boxed(),
            RESTORE_WORKTREE => {
                // A task of its own: a checkout must not stop halfway when nobody waits any more.
                let restored = async move {
                    let restored = tokio::spawn(restore_worktree(input)).await;
                    restored.unwrap_or_else(|error| Err(error.to_string()))
                };
                restored.boxed()
            }
            PROVIDER_ENVIRONMENT => {
                let settings = (inputs.settings)();
                async move { provider_environment::answer(settings.await.as_deref(), &input) }
                    .boxed()
            }
            PORTS => async move { ports(&input) }.boxed(),
            // The browser here unloads its pages itself, and only agents that run in Node stand
            // behind a command.
            "previewBeforeClose" | "previewCommandStop" => {
                std::future::ready(Ok(Value::Null)).boxed()
            }
            "previewServerState" => {
                let state = json!({ "pids": [std::process::id()], "commandVariables": [] });
                std::future::ready(Ok(state)).boxed()
            }
            "previewClearProfile" => clear_profile(inputs.state_dir.clone(), input).boxed(),
            UPDATE_SETTINGS => {
                let devices = Arc::clone(&inputs.devices);
                async move { devices.update(input).await }.boxed()
            }
            READ_SECRETS => {
                let devices = Arc::clone(&inputs.devices);
                async move { devices.read_secrets(&input).await }.boxed()
            }
            _ => return None,
        };
        let answer =
            answer.map(|answer| answer.map_err(|message| vec![CauseReason::Die(json!(message))]));
        Some(answer.boxed())
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
