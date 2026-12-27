#![allow(dead_code)]

//! What `vcs_write::pull` still leaves to Node: a `cwd` its decode trims, and a folder without a
//! repository, which `ensureGitCommand` of `apps/server/src/git/GitWorkflowService.ts` refuses.

use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

use crate::git_command_error::plain_error;
use crate::git_resolve_pull_request::unresolved_repository;
use crate::methods::{HandBack, hand_back_because};
use crate::vcs_driver_registry::VcsDriverRegistry;

/// `VcsPullInput`, as its decode leaves it; `None` is a payload Node refuses.
pub fn read_cwd(payload: &Value) -> Option<&str> {
    let cwd = js_trim(payload.get("cwd")?.as_str()?);
    (!cwd.is_empty()).then_some(cwd)
}

/// The answer to a pull that Node gave no `repository` lease for, so nothing has run: the refusal
/// of a folder without a repository, or else the request goes to Node.
pub async fn without_lease(vcs: &VcsDriverRegistry, cwd: &str) -> Failure {
    match unresolved_repository(vcs, cwd).await {
        Ok(()) => hand_back_because(HandBack::Lease),
        Err(Failure::Fail(cause)) => {
            let mut error = plain_error(
                "GitWorkflowService.pullCurrentBranch",
                "vcs-route",
                cwd,
                "Failed to resolve the VCS driver for this Git command.",
            );
            error["cause"] = cause;
            Failure::Fail(error)
        }
        Err(other) => other,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::project::project_service::test_fixture::{git, native, temp_directory};

    #[tokio::test]
    async fn refuses_a_folder_without_a_repository_as_node_does() {
        let (_folder, root) = temp_directory("vcs-pull-");
        std::fs::create_dir_all(Path::new(&root).join("repos/plain")).unwrap();
        let recorded = include_str!("../../../../fixtures/golden/vcs.pull/node.ndjson");
        let escaped = serde_json::to_string(&root).unwrap();
        let recorded = recorded.replace("<root>", escaped.trim_matches('"'));
        let mut compared = 0;
        for line in recorded.lines() {
            let case: Value = serde_json::from_str(line).unwrap();
            let cwd = read_cwd(&case["payload"]).expect("payload");
            let expected = &case["exit"]["err"]["reasons"][0]["error"];
            assert_eq!(expected["cwd"], cwd, "{}", case["name"]);
            if expected["command"] != "vcs-route" {
                continue;
            }
            let answer = without_lease(&crate::vcs_driver_registry::layer(), cwd).await;
            assert_eq!(answer, Failure::Fail(expected.clone()), "{}", case["name"]);
            compared += 1;
        }
        assert_eq!(compared, 2);
    }

    #[tokio::test]
    async fn leaves_a_repository_whose_lease_was_refused_to_node() {
        let (_folder, root) = temp_directory("vcs-pull-");
        let repository = native(format!("{root}/repository"));
        std::fs::create_dir(&repository).unwrap();
        git(&repository, &["init", "--quiet"]);
        assert_eq!(
            without_lease(&crate::vcs_driver_registry::layer(), &repository).await,
            hand_back_because(HandBack::Lease)
        );
    }

    #[test]
    fn reads_the_folder_as_node_does() {
        assert_eq!(
            read_cwd(&json!({ "cwd": "\u{feff} /repo\n" })),
            Some("/repo")
        );
        for payload in [json!({}), json!({ "cwd": " " }), json!({ "cwd": 1 })] {
            assert_eq!(read_cwd(&payload), None, "{payload}");
        }
    }
}
