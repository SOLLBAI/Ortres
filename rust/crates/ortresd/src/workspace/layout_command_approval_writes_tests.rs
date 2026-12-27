#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use pretty_assertions::assert_eq;

use super::*;
use crate::methods::{HandBack, hand_back_because};
use crate::owned_tables::testing::{HEAD, TestTables, tables, tables_expecting};

const APPROVALS: &str = "
    CREATE TABLE layout_command_approvals (
      project_id TEXT NOT NULL, kind TEXT NOT NULL, command_hash TEXT NOT NULL,
      approved_at TEXT NOT NULL, PRIMARY KEY (project_id, kind));";

struct World {
    tables: TestTables,
    root: String,
    _folder: tempfile::TempDir,
}

impl World {
    fn over(tables: TestTables) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().to_str().unwrap().to_owned();
        tables.node().execute_batch(APPROVALS).unwrap();
        Self {
            tables: tables.with_projects(&[]),
            root,
            _folder: folder,
        }
    }

    fn new() -> Self {
        Self::over(tables())
    }

    fn project(&self, id: &str, folder: &str) {
        let root = Path::new(&self.root).join(folder);
        std::fs::create_dir_all(&root).unwrap();
        self.tables.add_project(id, root.to_str().unwrap());
    }

    fn write_layout(&self, folder: &str, contents: &str) {
        std::fs::write(Path::new(&self.root).join(folder).join("t3.json"), contents).unwrap();
    }

    async fn approve(&self, payload: Value) -> Result<Value, Failure> {
        let input = ApproveLayoutCommandsInput::read(&payload).expect("payload");
        approve_layout_commands(&self.tables.owned, input).await
    }

    fn rows(&self) -> Vec<(String, String)> {
        let node = self.tables.node();
        let mut statement = node
            .prepare("SELECT kind, command_hash FROM layout_command_approvals ORDER BY kind")
            .unwrap();
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)));
        rows.unwrap().collect::<Result<_, _>>().unwrap()
    }
}

/// `approved` of the kit: each declared command's answer.
fn approved(answer: &Value) -> Vec<bool> {
    let commands = answer["commands"].as_array().unwrap();
    (commands.iter())
        .map(|command| command["approved"].as_bool().unwrap())
        .collect()
}

#[tokio::test]
async fn answers_the_recorded_requests_as_node_does() {
    let world = World::new();
    world.project("p-lay", "lay");
    world.project("p-multi", "multi");
    world.write_layout(
        "lay",
        "{\n  // comment\n  \"worktreeLayout\": { \"create\": \"make layout\", \"remove\": \"make clean\", },\n}\n",
    );
    let recorded =
        include_str!("../../../../fixtures/golden/workspace.approveLayoutCommands/node.ndjson");
    assert_eq!(recorded.lines().count(), 7);
    for line in recorded.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let answer = match world.approve(case["payload"].clone()).await {
            Ok(value) => json!({ "ok": value }),
            Err(Failure::Fail(error)) => json!({
                "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] }
            }),
            Err(other) => panic!("{}: {other:?}", case["name"]),
        };
        assert_eq!(answer, case["exit"], "{}", case["name"]);
    }
}

/// The approvals of `runs a project's layout command only once its exact text is approved`.
#[tokio::test]
async fn an_approval_is_of_the_exact_text() {
    let world = World::new();
    world.project("p", "shop");
    let layout = |create: &str, remove: &str| {
        let file = json!({ "worktreeLayout": { "create": create, "remove": remove } });
        world.write_layout("shop", &file.to_string());
    };
    let look = json!({ "projectId": "p", "approvals": [] });
    layout("create-1", "remove-1");
    assert_eq!(
        approved(&world.approve(look.clone()).await.unwrap()),
        [false, false]
    );
    let approvals = json!([
        { "kind": "create", "command": "create-1" },
        { "kind": "remove", "command": "remove-1" },
    ]);
    let answer = world.approve(json!({ "projectId": "p", "approvals": approvals }));
    assert_eq!(approved(&answer.await.unwrap()), [true, true]);
    // New text is a new command: the approval of the old one does not carry over.
    layout("create-2", "remove-2");
    assert_eq!(
        approved(&world.approve(look.clone()).await.unwrap()),
        [false, false]
    );
    // The old text coming back is the approved text again.
    layout("create-1", "remove-1");
    assert_eq!(approved(&world.approve(look).await.unwrap()), [true, true]);
}

#[tokio::test]
async fn a_second_approval_replaces_the_first_and_null_withdraws_one_kind() {
    let world = World::new();
    world.project("p", "shop");
    let approve = |kind: &str, command: Option<&str>| {
        world.approve(json!({
            "projectId": "p",
            "approvals": [{ "kind": kind, "command": command }],
        }))
    };
    approve("create", Some("one")).await.unwrap();
    approve("create", Some("two")).await.unwrap();
    approve("remove", Some("three")).await.unwrap();
    let hash = |command: &str| command_hash(command).unwrap();
    assert_eq!(
        world.rows(),
        [
            ("create".to_owned(), hash("two")),
            ("remove".to_owned(), hash("three")),
        ]
    );
    approve("create", None).await.unwrap();
    assert_eq!(world.rows(), [("remove".to_owned(), hash("three"))]);
}

#[tokio::test]
async fn an_approval_for_a_project_that_is_gone_is_kept_as_node_keeps_it() {
    let world = World::new();
    let answer = world.approve(json!({
        "projectId": "gone",
        "approvals": [{ "kind": "create", "command": "x" }],
    }));
    let error = TaskFolderError {
        operation: "read".to_owned(),
        detail: "Project gone was not found.".to_owned(),
        cause: None,
    };
    assert_eq!(answer.await, Err(failure(error)));
    assert_eq!(world.rows().len(), 1);
}

#[test]
fn a_write_that_finds_the_database_locked_tells_the_error_node_tells() {
    let world = World::new();
    let approval = Approval {
        kind: WorktreeLayoutCommandKind::Create,
        command: Some("make".to_owned()),
    };
    let other = world.tables.node();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let connection = world.tables.node();
    connection.busy_timeout(Duration::ZERO).unwrap();
    let error = set(&connection, "p", &approval, "now").unwrap_err();
    // Recorded from `TaskFolderError` encoded in Node, with another process in a transaction.
    let message = "Failed to execute statement";
    assert_eq!(
        failure(error),
        Failure::Fail(json!({
            "_tag": "TaskFolderError",
            "operation": "approve",
            "detail": "Could not read the worktree layout command approvals.",
            "cause": {
                "name": "effect/sql/SqlError",
                "message": message,
                "cause": {
                    "name": "effect/sql/SqlError/LockTimeoutError",
                    "message": message,
                    "cause": { "name": "Error", "message": "database is locked" },
                },
            },
        }))
    );
}

#[tokio::test]
async fn a_database_of_a_newer_build_is_left_to_node_unwritten() {
    let world = World::over(tables_expecting(HEAD - 1));
    world.project("p", "shop");
    let answer = world.approve(json!({
        "projectId": "p",
        "approvals": [{ "kind": "create", "command": "x" }],
    }));
    assert_eq!(answer.await, Err(hand_back_because(HandBack::Db)));
    assert_eq!(world.rows(), []);
}

#[test]
fn takes_every_payload_node_takes_and_no_other() {
    let approvals = |command: Value| json!({ "projectId": "p", "approvals": [{ "kind": "create", "command": command }] });
    let read = |payload: &Value| ApproveLayoutCommandsInput::read(payload);
    let longest = "é".repeat(COMMAND_MAX_LENGTH);
    for command in [json!(null), json!(""), json!(" make "), json!(longest)] {
        let input = read(&approvals(command.clone())).expect("taken");
        assert_eq!(json!(input.approvals[0].command), command);
    }
    let trimmed = read(&json!({ "projectId": " p\n", "approvals": [] })).expect("taken");
    assert_eq!(trimmed.project_id, "p");
    for payload in [
        approvals(json!("é".repeat(COMMAND_MAX_LENGTH + 1))),
        approvals(json!(1)),
        json!({ "projectId": " ", "approvals": [] }),
        json!({ "projectId": "p" }),
        json!({ "projectId": "p", "approvals": [{ "kind": "create" }] }),
        json!({ "projectId": "p", "approvals": [{ "kind": "start", "command": "x" }] }),
    ] {
        assert_eq!(read(&payload), None, "{payload}");
    }
}
