//! `spawnAndCollect` (packages/provider-core/src/server/snapshotProbe.ts) with real processes.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use ortres_provider::provider_core::server_snapshot_probe::ProbeCommands;
use ortres_provider::provider_opencode::server_open_code_runtime_environment::is_windows_command_not_found;
use ortres_provider::server_status::CommandResult;
use ortres_shared::host_process;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use serde_json::Value;

use crate::process::node_child_process_spawner::NodeChildProcessSpawner;
use crate::process_runner::ChildProcessSpawner as _;

const MAX_PROBE_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
/// `PROBE_FORCE_KILL_AFTER`, for a program that ignores being told to stop.
const FORCE_KILL_AFTER_MS: u64 = 1_000;

/// A probe that is dropped, as one that takes too long is, has its process ended.
pub fn live() -> ProbeCommands {
    limited(MAX_PROBE_OUTPUT_BYTES)
}

fn limited(max_bytes: usize) -> ProbeCommands {
    ProbeCommands {
        spawn_and_collect: Arc::new(move |binary_path, args, environment, cwd| {
            async move {
                // It looks for the program on the disk.
                let named = binary_path.clone();
                let resolved = tokio::task::spawn_blocking(move || {
                    let options = SpawnCommandOptions {
                        env: Some(environment.clone()),
                        extend_env: None,
                        bypass_npm_shim: None,
                    };
                    let command = resolve_spawn_command(&named, &args, &options);
                    (command, environment)
                });
                let (command, environment) = resolved.await.map_err(|error| error.to_string())?;
                let platform = host_process::platform();
                // Starting it would look on the PATH of this process too, which Node does not.
                if platform == "win32"
                    && !command.shell
                    && command.command == binary_path
                    && !binary_path.contains(['/', '\\', ':'])
                {
                    return Err(format!("Provider command {binary_path} was not found."));
                }
                let child = NodeChildProcessSpawner::default()
                    .spawn(
                        command.command,
                        command.args,
                        cwd,
                        Some(environment),
                        false,
                        command.shell,
                        FORCE_KILL_AFTER_MS,
                    )
                    .await
                    .map_err(|error| message(&error))?;
                let (stdout, stderr, code) = tokio::try_join!(
                    collect(child.stdout(), max_bytes),
                    collect(child.stderr(), max_bytes),
                    child
                        .exit_code()
                        .map(|code| code.map_err(|error| message(&error))),
                )?;
                for (name, truncated) in [("stdout", stdout.truncated), ("stderr", stderr.truncated)]
                {
                    if truncated {
                        return Err(format!(
                            "Provider status check produced too much {name} (limit {max_bytes} bytes). Check the configured executable or wrapper in this environment's terminal."
                        ));
                    }
                }
                let result = CommandResult {
                    stdout: String::from_utf8_lossy(&stdout.bytes).into_owned(),
                    stderr: String::from_utf8_lossy(&stderr.bytes).into_owned(),
                    code: i64::from(code),
                };
                if is_windows_command_not_found(platform, result.code, &result.stderr) {
                    return Err(format!(
                        "Provider command {binary_path} was not found (exit code {code})."
                    ));
                }
                Ok(result)
            }
            .boxed()
        }),
        sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
    }
}

/// `PlatformError.message`, whose first word is what the status checks look at.
fn message(error: &Value) -> String {
    let message = error["message"].as_str().or_else(|| error.as_str());
    message.map_or_else(|| error.to_string(), str::to_owned)
}

struct Collected {
    bytes: Vec<u8>,
    truncated: bool,
}

/// Reads to the end also past the limit: ending a process on Windows takes longer than that.
async fn collect(
    mut stream: BoxStream<'static, Result<Vec<u8>, Value>>,
    max_bytes: usize,
) -> Result<Collected, String> {
    let mut collected = Collected {
        bytes: Vec::new(),
        truncated: false,
    };
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| message(&error))?;
        let room = max_bytes - collected.bytes.len();
        let kept = chunk.get(..room).unwrap_or(&chunk);
        collected.truncated |= chunk.len() > room;
        collected.bytes.extend_from_slice(kept);
    }
    Ok(collected)
}

#[cfg(test)]
#[path = "probe_commands_tests.rs"]
mod tests;
