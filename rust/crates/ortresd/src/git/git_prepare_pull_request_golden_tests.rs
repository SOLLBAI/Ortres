//! The cases of `fixtures/golden/git.preparePullRequestThread`, over the real providers and locks,
//! with Node answered by a fake and `glab` and `ssh` by the recording's own scripts.

use std::sync::atomic::{AtomicU64, Ordering};

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::git_prepare_pull_request_inputs::NodePullRequestInputs;
use crate::project::project_clone_node::test_node;
use crate::source_control::source_control_services::tests::services_for;
use crate::vcs_branch::VcsState;

const SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/golden/git.preparePullRequestThread/repos.sh"
);
const RECORDED: &str =
    include_str!("../../../../fixtures/golden/git.preparePullRequestThread/node.ndjson");

/// The worktree folder's name ends in a hash of the repository's path.
fn masked(mut exit: Value) -> Value {
    if let Some(path) = exit.pointer_mut("/ok/worktreePath")
        && let Some((stem, _)) = path.as_str().and_then(|path| path.rsplit_once('-'))
    {
        *path = json!(format!("{stem}-<hash>"));
    }
    exit
}

#[tokio::test]
async fn answers_the_recorded_requests_as_node_does() {
    let (_folder, root) = temp_directory("prepare-pull-request-golden-");
    let built = Command::new("sh").args([SCRIPT, &root]).status().unwrap();
    assert!(built.success());
    let base = format!("{root}/base");

    let vcs = Arc::new(VcsState::default());
    let leases = Arc::new(AtomicU64::new(0));
    let (taken, home, worktrees) = (
        Arc::clone(&leases),
        root.clone(),
        format!("{base}/worktrees"),
    );
    let node = test_node::start_on(Arc::clone(vcs.node()), move |tag, _| {
        Exit::Success(match tag {
            "vcsCheckoutIdle" | "vcsWriteLeaseRenew" => json!(true),
            "vcsWriteLease" => {
                taken.fetch_add(1, Ordering::SeqCst);
                Value::Null
            }
            "vcsWriteRelease" => {
                taken.fetch_sub(1, Ordering::SeqCst);
                Value::Null
            }
            "vcsCreateWorktreePlan" => json!({
                "worktreesDirectory": "",
                "defaultWorktreesDir": worktrees,
                "home": home,
                "submodules": null,
                "fastCheckout": false,
            }),
            _ => Value::Null,
        })
    });

    let path = std::env::var("PATH").unwrap();
    let environment = HashMap::from([
        ("PATH".to_owned(), format!("{root}/bin:{path}")),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
    ]);
    let services = services_for(Path::new(&root), Arc::clone(vcs.node()), environment).await;
    let host = HostGit::new("git".to_owned(), Arc::clone(&services.definitions))
        .locked_by(Arc::clone(vcs.node()));
    let services = PreparePullRequestServices {
        vcs: Arc::clone(&services.vcs),
        providers: Arc::clone(&services.providers),
        definitions: Arc::clone(&services.definitions),
        git: Arc::new(host),
        inputs: Arc::new(NodePullRequestInputs { vcs }),
    };

    let cases: Vec<Value> = RECORDED
        .lines()
        .map(|line| {
            let line = line.replace("<root>", &root).replace("<base>", &base);
            serde_json::from_str(&line).unwrap()
        })
        .collect();
    assert_eq!(cases.len(), 6);
    for case in cases {
        let input = PreparePullRequestThreadInput::read(&case["payload"]).unwrap();
        let exit = match prepare_pull_request_thread(&services, input).await {
            Ok(value) => json!({ "ok": value }),
            Err(Failure::Fail(error)) => json!({
                "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] }
            }),
            other => panic!("{}: {other:?}", case["name"]),
        };
        assert_eq!(masked(exit), case["exit"], "{}", case["name"]);
    }

    let asked = node.asked();
    let locks: Vec<&str> = (asked.iter())
        .filter(|(tag, _)| tag == "vcsWriteLease")
        .filter_map(|(_, payload)| payload["lock"].as_str())
        .collect();
    for lock in ["checkout", "repository", "config"] {
        assert!(locks.contains(&lock), "{lock}: {locks:?}");
    }
    assert_eq!(
        leases.load(Ordering::SeqCst),
        0,
        "a lease was not given back"
    );
}
