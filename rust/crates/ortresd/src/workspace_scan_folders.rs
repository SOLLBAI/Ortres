//! `workspace.scanFolders`: `scan` of `apps/server/src/workspace/WorkspaceFolders.ts`, ported in
//! `workspace/workspace_folders.rs`.

use ortres_fs::read_file::is_plain_root;
use ortres_paths::expand_home_path;
use serde_json::{Value, json};

use crate::methods::is_untrimmed;
use crate::workspace::workspace_folders::{
    HostFolderFileSystem, PROJECT_TRACKED_FOLDERS_MAX, scan_folders,
};

/// `WorkspaceScanFoldersInput`; anything it would reject or trim goes to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    payload
        .get("workspaceRoot")
        .and_then(Value::as_str)
        .is_some_and(|root| !root.is_empty() && is_untrimmed(root))
}

/// The scan or its `WorkspaceFoldersError`. `None` is a root that depends on Node's own working
/// directory.
pub fn answer(payload: &Value, home: &str) -> Option<Result<Value, Value>> {
    let workspace_root = payload.get("workspaceRoot")?.as_str()?;
    if !is_plain_root(&expand_home_path(workspace_root, home)) {
        return None;
    }
    match scan_folders(
        &HostFolderFileSystem,
        home,
        workspace_root,
        Some(PROJECT_TRACKED_FOLDERS_MAX),
    ) {
        Ok(result) => Some(Ok(json!({
            "workspaceRoot": result.workspace_root,
            "isGitRepository": result.is_git_repository,
            "codeWorkspaceFile": result.code_workspace_file,
            "folders": result.folders,
        }))),
        Err(error) => Some(Err(json!({
            "_tag": "WorkspaceFoldersError",
            "operation": error.operation,
            "detail": error.detail,
        }))),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use std::path::{Path, PathBuf};

    use ortres_fs::read_file::node_realpath;
    use pretty_assertions::assert_eq;

    use super::*;

    fn golden() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/workspace.scanFolders")
    }

    /// The recording names Windows paths under `<ROOT>`.
    fn localize(value: Value, root: &str) -> Value {
        match value {
            Value::String(text) if text.contains("<ROOT>") => {
                let text = if cfg!(windows) {
                    text
                } else {
                    text.replace('\\', "/")
                };
                json!(text.replace("<ROOT>", root))
            }
            Value::Array(items) => items.into_iter().map(|item| localize(item, root)).collect(),
            Value::Object(members) => members
                .into_iter()
                .map(|(key, member)| (key, localize(member, root)))
                .collect::<serde_json::Map<_, _>>()
                .into(),
            value => value,
        }
    }

    #[test]
    fn answers_like_node() {
        let dir = tempfile::tempdir().expect("dir");
        let tree: Value = serde_json::from_str(
            &std::fs::read_to_string(golden().join("tree.json")).expect("tree"),
        )
        .expect("tree json");
        for folder in tree["dirs"].as_array().expect("dirs") {
            std::fs::create_dir_all(dir.path().join(folder.as_str().expect("dir"))).expect("mkdir");
        }
        for (name, text) in tree["files"].as_object().expect("files") {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, text.as_str().expect("text")).expect("write");
        }
        let root = node_realpath(&dir.path().to_string_lossy()).expect("root");
        let recorded = std::fs::read_to_string(golden().join("node.ndjson")).expect("recording");
        assert_eq!(recorded.lines().count(), 9);
        for line in recorded.lines() {
            let case = localize(serde_json::from_str(line).expect("case"), &root);
            assert!(is_valid_input(&case["payload"]), "{}", case["name"]);
            let exit = match answer(&case["payload"], "/unused-home") {
                Some(Ok(value)) => json!({ "ok": value }),
                Some(Err(error)) => json!({ "err": error }),
                None => panic!("{} was handed back", case["name"]),
            };
            assert_eq!(exit, case["exit"], "{}", case["name"]);
        }
    }

    #[test]
    fn expands_the_home_folder() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::create_dir_all(dir.path().join("code/app/.git")).expect("mkdir");
        let home = node_realpath(&dir.path().to_string_lossy()).expect("home");
        let found = answer(&json!({ "workspaceRoot": "~/code" }), &home)
            .expect("answered")
            .expect("scanned");
        assert_eq!(found["folders"][0]["name"], json!("app"));
    }

    #[test]
    fn leaves_other_inputs_to_node() {
        for payload in [
            json!({}),
            json!({ "workspaceRoot": "" }),
            json!({ "workspaceRoot": " /work" }),
            json!({ "workspaceRoot": 1 }),
        ] {
            assert!(!is_valid_input(&payload), "{payload}");
        }
        assert_eq!(
            answer(&json!({ "workspaceRoot": "relative" }), "/home"),
            None
        );
    }
}
