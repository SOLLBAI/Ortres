//! Starts the commands that update the providers. Most need npm, which is there only where the user
//! installed Node, so one that cannot start says what to install.

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_provider::claude_launch::lacks_its_node;
use ortres_shared::host_process;
use serde_json::{Value, json};

use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};

pub struct UpdateCommands<Spawner>(pub Spawner);

fn missing(command: &str) -> Value {
    let hint = if command == "npm" {
        "Install Node.js, which brings npm"
    } else {
        "Install it"
    };
    let message = format!(
        "`{command}` is not installed, or not on the PATH of this server. {hint}, or update the provider yourself."
    );
    json!({ "message": message })
}

fn missing_node(command: &str) -> Value {
    let message = format!(
        "`{command}` runs in Node.js, and node is not on the PATH of this server. Install Node.js, or update the provider yourself."
    );
    json!({ "message": message })
}

/// What the command finds in its environment.
fn environment(env: Option<&HashMap<String, String>>, extend_env: bool) -> HashMap<String, String> {
    let own = env.is_none() || extend_env;
    let host = own.then(host_process::environment).into_iter().flatten();
    let mut environment: HashMap<_, _> = host
        .filter_map(|(name, value)| Some((name, value?)))
        .collect();
    environment.extend(env.cloned().unwrap_or_default());
    environment
}

impl<Spawner: ChildProcessSpawner> ChildProcessSpawner for UpdateCommands<Spawner> {
    fn spawn(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Option<HashMap<String, String>>,
        extend_env: bool,
        shell: bool,
        force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        // The command of a shell is a whole line, of a program that was found.
        if !shell && lacks_its_node(&command, &environment(env.as_ref(), extend_env)) {
            return std::future::ready(Err(missing_node(&command))).boxed();
        }
        let named = command.clone();
        let spawned = self.0.spawn(
            command,
            args,
            cwd,
            env,
            extend_env,
            shell,
            force_kill_after_ms,
        );
        async move {
            spawned.await.map_err(|error| {
                // A folder that is gone is a `NotFound` too, of the module "FileSystem".
                let reason = &error["reason"];
                if reason["_tag"] == "NotFound" && reason["module"] == "ChildProcess" {
                    missing(&named)
                } else {
                    error
                }
            })
        }
        .boxed()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::provider::provider_maintenance_runner::update_command_spawner;
    use crate::test_program::write_program;

    /// The failure to start `command` where only `folder` is on PATH.
    async fn failure(command: &str, folder: &std::path::Path) -> Option<Value> {
        let path = folder.to_string_lossy().into_owned();
        let env = HashMap::from([("PATH".to_owned(), path)]);
        let spawner = UpdateCommands(update_command_spawner());
        let spawned = spawner.spawn(
            command.to_owned(),
            Vec::new(),
            None,
            Some(env),
            false,
            false,
            1_000,
        );
        let limit = std::time::Duration::from_secs(20);
        tokio::time::timeout(limit, spawned).await.unwrap().err()
    }

    #[tokio::test]
    async fn a_command_that_is_not_there_says_what_to_install() {
        let folder = tempfile::tempdir().unwrap();
        let npm = failure("npm", folder.path()).await.unwrap();
        assert_eq!(npm, missing("npm"));
        let message = npm["message"].as_str().unwrap();
        assert!(message.contains("Install Node.js"), "{message}");
        let made_up = "ortres-made-up-installer";
        assert_eq!(
            failure(made_up, folder.path()).await,
            Some(missing(made_up))
        );
    }

    #[tokio::test]
    async fn a_deleted_folder_is_not_a_missing_command() {
        let folder = tempfile::tempdir().unwrap();
        let gone = folder.path().to_string_lossy().into_owned();
        folder.close().unwrap();
        let spawned = UpdateCommands(update_command_spawner()).spawn(
            "ortres-made-up-installer".to_owned(),
            Vec::new(),
            Some(gone),
            None,
            false,
            false,
            1_000,
        );
        let error = spawned.await.err().unwrap();
        assert_eq!(error["reason"]["module"], "FileSystem");
    }

    #[tokio::test]
    async fn a_script_without_its_node_is_not_started() {
        let folder = tempfile::tempdir().unwrap();
        let (name, script) = if cfg!(windows) {
            ("npm.cmd", "@ECHO off\r\nSET \"_prog=node\"\r\n")
        } else {
            ("npm", "#!/usr/bin/env node\n")
        };
        write_program(folder.path().join(name), script);
        assert_eq!(
            failure("npm", folder.path()).await,
            Some(missing_node("npm"))
        );
    }
}
