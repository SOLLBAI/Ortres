//! The errors of `WorkspaceEntries.ts`, its mapping in `apps/server/src/ws.ts` and
//! `readWorkflowScript`, for a server without Node. With Node each of these requests is left to it.

use std::io::ErrorKind;

use ortres_fs::browse::Unbrowsed;
use ortres_fs::collation::alone;
use ortres_fs::workflow_script::Unread;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_shared::host_process::platform;
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use crate::list_entries::node_fs_error;
use crate::nested_defect::caused_by;
use crate::project::project_service::defect::workspace_paths_defect;
use crate::workspace_paths::{WorkspacePathsError, make};

/// The methods that read what is in a project's folder.
#[derive(Clone, Copy)]
pub enum Listing {
    Entries,
    Search,
    Contents,
}

fn utf16_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The failure of a listing that found nothing to answer; `left` where Node answers instead.
/// It asks for the folder again, so it is not for the async threads.
pub fn unlisted(listing: Listing, payload: &Value, home: &str, left: Failure) -> Failure {
    if alone() {
        Failure::Fail(listing_error(listing, payload, home))
    } else {
        left
    }
}

fn listing_error(listing: Listing, payload: &Value, home: &str) -> Value {
    let cwd = js_trim(payload["cwd"].as_str().unwrap_or_default());
    let query = payload["query"].as_str().unwrap_or_default();
    let (tag, message, query) = match listing {
        Listing::Entries => (
            "ProjectListEntriesError",
            format!("Failed to list workspace entries in '{cwd}'."),
            None,
        ),
        Listing::Search => (
            "ProjectSearchEntriesError",
            format!("Failed to search workspace entries in '{cwd}'."),
            Some(js_trim(query)),
        ),
        Listing::Contents => (
            "ProjectSearchContentsError",
            format!("Failed to search workspace contents in '{cwd}'."),
            Some(query),
        ),
    };
    let mut error = json!({ "_tag": tag, "cwd": cwd, "message": message });
    if let Some(query) = query {
        error["queryLength"] = json!(utf16_length(query));
        error["limit"] = payload["limit"].clone();
    }
    match make(home.to_owned()).normalize_workspace_root(cwd, false) {
        Err(refused) => {
            let (failure, root) = match &refused {
                WorkspacePathsError::NotDirectory(error) => (
                    "workspace_root_not_directory",
                    &error.normalized_workspace_root,
                ),
                WorkspacePathsError::StatFailed(error) => (
                    "workspace_root_stat_failed",
                    &error.normalized_workspace_root,
                ),
                WorkspacePathsError::NotExists(error) => {
                    ("workspace_root_not_found", &error.normalized_workspace_root)
                }
                WorkspacePathsError::CreateFailed(error) => (
                    "workspace_root_create_failed",
                    &error.normalized_workspace_root,
                ),
                WorkspacePathsError::OutsideRoot(error) => {
                    ("workspace_root_not_found", &error.workspace_root)
                }
            };
            error["failure"] = json!(failure);
            error["normalizedCwd"] = json!(root);
            if let WorkspacePathsError::StatFailed(stat) = &refused {
                error["detail"] = json!(stat.phase.as_str());
            }
            error["cause"] = workspace_paths_defect(&refused);
        }
        // The index does not say whether it was refused, as for a home folder, or took too long.
        Ok(root) => {
            let message = format!("Failed to create the workspace search index for '{root}'.");
            error["failure"] = json!("search_index_create_failed");
            error["detail"] = json!("The files in this folder could not be indexed.");
            error["cause"] = error_defect("WorkspaceSearchIndexCreateFailed", &message);
            error["normalizedCwd"] = json!(root);
        }
    }
    error
}

/// `FilesystemBrowseError`.
pub fn unbrowsed(payload: &Value, reason: Unbrowsed) -> Failure {
    let partial_path = payload["partialPath"].as_str().unwrap_or_default();
    let cwd = payload["cwd"].as_str();
    let from = cwd.map_or_else(String::new, |cwd| format!(" from '{cwd}'"));
    let mut error = json!({
        "_tag": "FilesystemBrowseError",
        "partialPath": partial_path,
        "message": format!("Failed to browse filesystem path '{partial_path}'{from}."),
    });
    if let Some(cwd) = cwd {
        error["cwd"] = json!(cwd);
    }
    match reason {
        Unbrowsed::WindowsPath => {
            let platform = platform();
            let message = format!(
                "Windows-style workspace path '{partial_path}' is not supported on '{platform}'{from}."
            );
            error["failure"] = json!("windows_path_unsupported");
            error["platform"] = json!(platform);
            error["cause"] = error_defect("WorkspaceEntriesWindowsPathUnsupportedError", &message);
        }
        Unbrowsed::NoProject => {
            let message = format!(
                "A current project is required to browse relative workspace path '{partial_path}'."
            );
            error["failure"] = json!("current_project_required");
            error["cause"] = error_defect("WorkspaceEntriesCurrentProjectRequiredError", &message);
        }
        Unbrowsed::Unread(parent_path, cause) => {
            let message = format!(
                "Failed to read workspace directory '{parent_path}' while browsing '{partial_path}'{from}."
            );
            error["failure"] = json!("read_directory_failed");
            if cause.kind() == ErrorKind::NotFound {
                error["pathMissing"] = json!(true);
            }
            let cause = node_fs_error(&cause, "scandir", &parent_path);
            error["cause"] = caused_by("WorkspaceEntriesReadDirectoryError", &message, cause);
            error["parentPath"] = json!(parent_path);
        }
    }
    Failure::Fail(error)
}

/// `OrchestrationGetWorkflowScriptError`.
pub fn unread_script(unread: &Unread) -> Failure {
    let message = match unread.reason {
        "invalid-path" => "Workflow files must be absolute paths with the expected extension.",
        "root-unavailable" => "Workflow file root unavailable.",
        "not-found" => "Workflow file not found.",
        "outside-root" => "Path is outside the workflow files root.",
        "not-js" => "Resolved file has the wrong extension.",
        "not-regular-file" => "Workflow file is not a regular file.",
        "changed-during-read" => "Workflow file changed between resolution and open.",
        _ => "Workflow file read failed.",
    };
    Failure::Fail(json!({
        "_tag": "OrchestrationGetWorkflowScriptError",
        "reason": unread.reason,
        "scriptPath": unread.path,
        "cause": error_defect("OrchestrationWorkflowFileError", message),
    }))
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests {
    use ortres_fs::browse::browse_alone;
    use ortres_fs::read_file::node_realpath;
    use ortres_fs::workflow_script::read;
    use pretty_assertions::assert_eq;

    use super::*;

    /// What a Node server answered, for the folder and the home of this test.
    fn recorded(folder: &str) -> Vec<Value> {
        let mut text =
            include_str!("../../../../fixtures/golden/folder_refusals/node.json").to_owned();
        if !cfg!(windows) {
            text = text.replace("\\\\", "/");
        }
        let escaped = serde_json::to_string(folder).unwrap();
        let separator = if cfg!(windows) { "\\\\" } else { "/" };
        let user = format!("{}{separator}user", escaped.trim_matches('"'));
        let text = text
            .replace("<user>", &user)
            .replace("<tmp>", escaped.trim_matches('"'));
        serde_json::from_str(&text).unwrap()
    }

    fn error(failure: Failure) -> Value {
        match failure {
            Failure::Fail(error) => error,
            Failure::Die(defect) => panic!("died: {defect}"),
        }
    }

    #[test]
    fn says_what_node_does() {
        let folder = tempfile::tempdir().unwrap();
        let root = node_realpath(&folder.path().to_string_lossy()).unwrap();
        let path = std::path::Path::new(&root);
        std::fs::write(path.join("file"), "x").unwrap();
        std::fs::write(path.join("outside.js"), "x").unwrap();
        std::fs::create_dir_all(path.join("user/.claude/projects/folder.js")).unwrap();
        let home = path.join("user").to_string_lossy().into_owned();
        let mut compared = 0;
        for case in recorded(&root) {
            let payload = &case["payload"];
            let mut expected = case["exit"]["cause"][0]["error"].clone();
            let listing = match case["tag"].as_str().unwrap() {
                "projects.listEntries" | "projects.listIgnoredFiles" => Some(Listing::Entries),
                "projects.searchEntries" => Some(Listing::Search),
                "projects.searchContents" => Some(Listing::Contents),
                _ => None,
            };
            let told = match (case["tag"].as_str().unwrap(), listing) {
                _ if expected.is_null() => continue,
                (_, Some(listing)) => listing_error(listing, payload, &home),
                ("filesystem.browse", _) => {
                    let partial = payload["partialPath"].as_str().unwrap();
                    let refused = browse_alone(partial, payload["cwd"].as_str(), &home);
                    error(unbrowsed(payload, refused.unwrap_err()))
                }
                ("orchestration.getWorkflowScript", _) => {
                    // Its own cause is left out here.
                    expected["cause"].as_object_mut().unwrap().remove("cause");
                    let unread = read(payload["scriptPath"].as_str().unwrap(), &home);
                    error(unread_script(&unread.unwrap_err()))
                }
                _ => continue,
            };
            assert_eq!(told, expected, "{case}");
            compared += 1;
        }
        assert_eq!(compared, 17);
    }

    #[test]
    fn says_so_of_a_folder_that_has_no_index() {
        let folder = tempfile::tempdir().unwrap();
        let cwd = folder.path().to_string_lossy();
        let payload = json!({ "cwd": cwd, "query": "ä𝕏", "limit": 5 });
        let error = listing_error(Listing::Search, &payload, "");
        assert_eq!(error["failure"], "search_index_create_failed");
        assert_eq!(error["queryLength"], 3);
    }
}
