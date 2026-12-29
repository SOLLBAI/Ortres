//! Against what Node answered (rust/fixtures/golden/work_without_node/node.json), one step after
//! another.

use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_clone_node::CREATE;
use crate::project::project_service::test_fixture::Fixture;

const NODE: &str = include_str!("../../../../fixtures/golden/work_without_node/node.json");
const PROJECTS: &str =
    "SELECT project_id, title, workspace_root FROM projection_projects ORDER BY project_id";

#[tokio::test]
async fn makes_and_finishes_the_projects_of_clones_as_node_does() {
    let recorded: Value = serde_json::from_str(NODE).unwrap();
    let fixture = Fixture::new();
    for step in recorded["clones"].as_array().unwrap() {
        // A service of its own for each: a clone may outlive the server that began it.
        let projects = fixture.service();
        let answer = if step["tag"] == CREATE {
            clone_created(&projects, &step["payload"]).await
        } else {
            clone_done(&projects, &step["payload"]).await
        };
        assert_eq!(answer.ok().as_ref(), step.get("answer"), "{}", step["name"]);
        let expected: Vec<Vec<Value>> = (step["projects"].as_array().unwrap().iter())
            .map(|row| {
                let columns = ["project_id", "title", "workspace_root"];
                columns.iter().map(|column| row[*column].clone()).collect()
            })
            .collect();
        assert_eq!(fixture.rows(PROJECTS).await, expected, "{}", step["name"]);
    }
}
