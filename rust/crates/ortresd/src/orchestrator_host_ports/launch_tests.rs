#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use crate::node_calls::test_link::FakeLink as _;
use futures::{FutureExt as _, StreamExt as _};
use ortres_protocol::message::Exit;
use ortres_shared::branch_names::{BranchNamingMode, BranchNamingOptions};
use ortres_shared::server_settings::ModelSelection;
use pretty_assertions::assert_eq;

use super::*;

async fn branch_name(answer: Value) -> (Result<String, String>, Value) {
    let node = Arc::<NodeCalls>::default();
    let mut requests = node.subscribe();
    let names = NodeBranchNames(Arc::clone(&node));
    let input = GenerateBranchName {
        naming: BranchNamingOptions {
            mode: BranchNamingMode::Semantic,
            prefix: "team".to_owned(),
            instructions: String::new(),
        },
        cwd: "/work".to_owned(),
        message: "Fix the login page".to_owned(),
        attachments: Vec::new(),
        context: None,
        model_selection: ModelSelection {
            instance_id: "replay".to_owned(),
            model: "multi-turn".to_owned(),
            options: None,
        },
        project_id: "project-1".to_owned(),
    };
    let (named, request) = tokio::join!(names.generate_branch_name(input), async {
        let request = requests.next().await.unwrap().unwrap().remove(0);
        node.answer(request["id"].as_u64().unwrap(), Exit::Success(answer));
        request
    });
    (named.map_err(|error| error.to_string()), request)
}

#[tokio::test]
async fn takes_nodes_branch_name_or_its_reason() {
    let (named, request) = branch_name(json!({ "value": { "branch": "team/fix-login" } })).await;
    assert_eq!(named, Ok("team/fix-login".to_owned()));
    assert_eq!(request["tag"], BRANCH_NAME);
    assert_eq!(
        request["payload"],
        json!({
            "naming": { "mode": "semantic", "prefix": "team", "instructions": "" },
            "cwd": "/work",
            "message": "Fix the login page",
            "attachments": [],
            "modelSelection": { "instanceId": "replay", "model": "multi-turn" },
            "projectId": "project-1",
        })
    );
    let (refused, _) = branch_name(json!({ "error": { "detail": "No model" } })).await;
    assert_eq!(refused, Err("No model".to_owned()));
    assert!(branch_name(json!({})).await.0.is_err());
}

#[test]
fn refuses_a_launch_while_ortresd_cannot_tell_of_the_clone() {
    let clones: &'static ProjectClones = Box::leak(Box::new(ProjectClones::new()));
    let ports = ClonesHere(clones);
    assert!(ports.reject_commands_during_clone("project-1").is_ok());
    clones.settle(None);
    assert!(ports.reject_commands_during_clone("project-1").is_err());
}

#[tokio::test]
async fn a_removal_waits_for_the_creation_of_its_path_only() {
    let creations = Creations::default();
    let claimed = Arc::<OnceLock<String>>::default();
    let running = creations.begin(Arc::clone(&claimed));
    claimed.set("/tree".to_owned()).unwrap();
    creations.ended("/other").await;
    let mut ended = Box::pin(creations.ended("/tree"));
    assert_eq!((&mut ended).now_or_never(), None);
    drop(running);
    ended.await;
}
