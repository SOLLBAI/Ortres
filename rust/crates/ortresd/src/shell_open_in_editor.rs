#![allow(dead_code)]

//! `shell.openInEditor`: `launchEditor` of apps/server/src/process/externalLauncher.ts.

use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt;
use ortres_protocol::{Failure, Router};
use ortres_shared::host_process;
use serde_json::{Value, json};

use crate::external_launcher::LaunchEditorPosition;
use crate::external_launcher::build_file_manager_reveal_power_shell_source::{
    ExternalLauncher, live,
};
use crate::external_launcher::is_usable_file_manager_command::{LaunchEditorInput, is_editor_id};
use crate::methods::{is_untrimmed, require_scope};

pub const SHELL_OPEN_IN_EDITOR: &str = "shell.openInEditor";

/// `Number.MAX_SAFE_INTEGER`, the largest `Schema.Int`.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

fn is_text(value: &Value) -> bool {
    value
        .as_str()
        .is_some_and(|text| !text.is_empty() && is_untrimmed(text))
}

fn is_positive_int(value: &Value) -> bool {
    value
        .as_i64()
        .is_some_and(|value| (1..=MAX_SAFE_INTEGER).contains(&value))
}

/// `LaunchEditorInput` of packages/contracts/src/editor.ts; what it would reject or rewrite goes to
/// Node, which answers an invalid one.
pub fn is_valid_input(payload: &Value) -> bool {
    let optional =
        |of: &Value, key: &str, is_valid: fn(&Value) -> bool| of.get(key).is_none_or(is_valid);
    payload.get("cwd").is_some_and(is_text)
        && payload["editor"].as_str().is_some_and(is_editor_id)
        && payload.get("position").is_none_or(|position| {
            position.is_object()
                && optional(position, "line", is_positive_int)
                && optional(position, "column", is_positive_int)
        })
        && optional(payload, "projectRoot", is_text)
        && optional(payload, "reveal", Value::is_boolean)
}

fn read_input(payload: &Value) -> Option<LaunchEditorInput> {
    let text = |key: &str| payload[key].as_str().map(str::to_owned);
    Some(LaunchEditorInput {
        cwd: text("cwd")?,
        editor: text("editor")?,
        position: payload
            .get("position")
            .map(|position| LaunchEditorPosition {
                line: position["line"].as_i64(),
                column: position["column"].as_i64(),
            }),
        project_root: text("projectRoot"),
        reveal: payload["reveal"].as_bool(),
    })
}

/// The launcher of this process. Its services copy the environment, which Node may still repair.
pub fn launcher() -> Arc<ExternalLauncher> {
    type Current = Option<(host_process::Environment, Arc<ExternalLauncher>)>;
    static CURRENT: Mutex<Current> = Mutex::new(None);

    let environment = host_process::environment();
    let mut current = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
    match &*current {
        Some((of, launcher)) if *of == environment => launcher.clone(),
        _ => {
            let launcher = Arc::new(live());
            *current = Some((environment, launcher.clone()));
            launcher
        }
    }
}

async fn open(launcher: Arc<ExternalLauncher>, payload: Value) -> Result<Value, Failure> {
    let input = read_input(&payload)
        .ok_or_else(|| Failure::Die(json!("Invalid payload for shell.openInEditor")))?;
    let runtime = tokio::runtime::Handle::current();
    // Looking for the editor and starting it wait for the disk.
    tokio::task::spawn_blocking(move || runtime.block_on(launcher.launch_editor(&input)))
        .await
        .map_err(|error| Failure::Die(json!(error.to_string())))?
        .map(|()| Value::Null)
        .map_err(|error| Failure::Fail(error.to_wire()))
}

pub fn route(
    router: Router,
    scopes: &Arc<Vec<String>>,
    launcher: impl Fn() -> Arc<ExternalLauncher> + Send + Sync + 'static,
) -> Router {
    let (scopes, launcher) = (scopes.clone(), Arc::new(launcher));
    router.unary(SHELL_OPEN_IN_EDITOR, move |payload, _| {
        let (scopes, launcher) = (scopes.clone(), launcher.clone());
        async move {
            require_scope(&scopes, "orchestration:operate")?;
            open(launcher(), payload).await
        }
        .boxed()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_inputs_node_keeps_as_they_are() {
        let taken = [
            json!({ "cwd": "/p", "editor": "vscode" }),
            json!({ "cwd": "/p", "editor": "file-manager", "reveal": true, "position": {} }),
            json!({
                "cwd": "/p/a.ts", "editor": "idea", "projectRoot": "/p",
                "position": { "line": 1, "column": MAX_SAFE_INTEGER },
            }),
        ];
        for input in taken {
            assert!(is_valid_input(&input), "{input}");
        }
        let left = [
            json!({ "editor": "vscode" }),
            json!({ "cwd": " /p", "editor": "vscode" }),
            json!({ "cwd": "", "editor": "vscode" }),
            json!({ "cwd": "/p", "editor": "emacs" }),
            json!({ "cwd": "/p", "editor": "vscode", "position": null }),
            json!({ "cwd": "/p", "editor": "vscode", "position": [] }),
            json!({ "cwd": "/p", "editor": "vscode", "position": { "line": 0 } }),
            json!({ "cwd": "/p", "editor": "vscode", "position": { "column": 1.5 } }),
            json!({ "cwd": "/p", "editor": "vscode", "projectRoot": "" }),
            json!({ "cwd": "/p", "editor": "vscode", "reveal": null }),
        ];
        for input in left {
            assert!(!is_valid_input(&input), "{input}");
        }
    }
}
