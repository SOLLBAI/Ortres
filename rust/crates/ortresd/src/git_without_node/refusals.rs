//! What a client gets on a server without Node where the ported Git methods would leave a request
//! to Node: a folder that is gone or is no repository, a Git that did not start, and a lock that
//! somebody else kept.

use ortres_fs::collation::alone;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use serde_json::{Value, json};

use crate::git_command_error::plain_error;
use crate::git_resolve_pull_request::unresolved_repository;
use crate::methods::{HandBack, hand_back_because, is_hand_back};
use crate::vcs_driver_registry::{VcsDriverResolveInput, layer};

/// Of every Git action whose lock another one held for too long.
pub const BUSY: &str = "The checkout is busy with another Git action. Try again when it is done.";

const LIST_REFS: &str = "GitWorkflowService.listRefs";

fn unroutable(operation: &str, cwd: &str, detail: &str, cause: Value) -> Failure {
    let mut error = plain_error(operation, "vcs-route", cwd, detail);
    error["cause"] = cause;
    Failure::Fail(error)
}

/// Node says why in the cause; here the reason is no longer known.
fn not_run(operation: &str, cwd: &str) -> Failure {
    let detail = "The Git command could not be started.";
    Failure::Fail(plain_error(operation, "git", cwd, detail))
}

/// `answer`, unless it hands back a write that nothing was written for.
pub async fn settle(
    operation: &str,
    payload: &Value,
    answer: Result<Value, Failure>,
) -> Result<Value, Failure> {
    let cwd = payload["cwd"].as_str().unwrap_or_default();
    match answer {
        Err(failure) if failure == hand_back_because(HandBack::Busy) => {
            Err(Failure::Fail(plain_error(operation, "git", cwd, BUSY)))
        }
        Err(failure) if alone() && is_hand_back(&failure) => Err(refused(operation, cwd).await),
        answer => answer,
    }
}

async fn refused(operation: &str, cwd: &str) -> Failure {
    match unresolved_repository(&layer(), cwd).await {
        Err(Failure::Fail(cause)) => {
            let detail = "Failed to resolve the VCS driver for this Git command.";
            unroutable(operation, cwd, detail, cause)
        }
        Ok(()) | Err(_) => not_run(operation, cwd),
    }
}

/// The failure of `GitWorkflowService.listRefs`.
pub async fn unlisted_refs(cwd: &str) -> Failure {
    let input = VcsDriverResolveInput {
        cwd: cwd.to_owned(),
        requested_kind: None,
    };
    match layer().detect(&input).await {
        Err(error) => {
            let detail = "Failed to detect a VCS repository for this Git command.";
            let cause = error_defect(error.tag(), &error.message());
            unroutable(LIST_REFS, cwd, detail, cause)
        }
        Ok(_) => not_run(LIST_REFS, cwd),
    }
}

/// The failure of a status or branch that could not be read; `left` where Node answers instead.
pub async fn unread(operation: &str, cwd: &str, left: Failure) -> Failure {
    if !alone() {
        return left;
    }
    let input = VcsDriverResolveInput {
        cwd: cwd.to_owned(),
        requested_kind: None,
    };
    let detected = layer().detect(&input).await;
    let detail = match &detected {
        Err(_) => "Failed to detect a VCS repository for this Git workflow.",
        Ok(_) => "The state of this repository could not be read.",
    };
    let mut error = json!({
        "_tag": "GitManagerError",
        "operation": operation,
        "cwd": cwd,
        "detail": detail,
    });
    if let Err(cause) = detected {
        error["cause"] = error_defect(cause.tag(), &cause.message());
    }
    Failure::Fail(error)
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::project::project_service::test_fixture::{git, native, temp_directory};

    fn error(failure: Failure) -> Value {
        match failure {
            Failure::Fail(error) => error,
            Failure::Die(defect) => panic!("died: {defect}"),
        }
    }

    #[tokio::test]
    async fn says_why_a_folder_takes_no_git_command_as_node_does() {
        let (_folder, root) = temp_directory("git-refusals-");
        let plain = native(format!("{root}/plain"));
        std::fs::create_dir(&plain).unwrap();
        let recorded = include_str!("../../../../fixtures/golden/folder_refusals/node.json");
        let recorded: Value = serde_json::from_str(recorded).unwrap();
        let mut compared = 0;
        for case in recorded.as_array().unwrap() {
            let expected = &case["exit"]["cause"][0]["error"];
            let Some("vcs-route") = expected["command"].as_str() else {
                continue;
            };
            let here = |text: &str| native(text.replace("<tmp>", &root).replace('\\', "/"));
            let cwd = here(expected["cwd"].as_str().unwrap());
            let told = error(refused(expected["operation"].as_str().unwrap(), &cwd).await);
            let mut expected = expected.clone();
            let message = expected["cause"]["message"].as_str().unwrap();
            let (before, _) = message.split_once("<tmp>").unwrap();
            expected["cause"]["message"] = json!(format!("{before}{cwd}."));
            expected["cwd"] = json!(cwd);
            assert_eq!(told, expected, "{case}");
            compared += 1;
        }
        assert_eq!(compared, 12);
    }

    #[tokio::test]
    async fn blames_git_in_a_repository() {
        let (_folder, root) = temp_directory("git-refusals-");
        let repository = native(format!("{root}/repository"));
        std::fs::create_dir(&repository).unwrap();
        git(&repository, &["init", "--quiet"]);
        let told = error(refused("GitWorkflowService.createRef", &repository).await);
        assert_eq!(
            told,
            json!({
                "_tag": "GitCommandError",
                "operation": "GitWorkflowService.createRef",
                "command": "git",
                "cwd": repository,
                "detail": "The Git command could not be started.",
            })
        );
    }

    #[tokio::test]
    async fn leaves_what_it_does_not_know_to_node() {
        let left = crate::methods::hand_back();
        assert_eq!(unread("a", "/a", left.clone()).await, left);
        assert_eq!(settle("a", &json!({}), Err(left.clone())).await, Err(left));
    }
}
