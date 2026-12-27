#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::*;
#[cfg(unix)]
use crate::workspace::task_folders::testkit::*;

#[test]
fn reads_what_node_decodes() {
    let create = |payload: Value| ProjectFolderWorktree::read(&payload);
    assert_eq!(
        create(json!({
            "cwd": " /repo ", "refName": " main", "newRefName": "fix\u{a0}", "path": null,
        })),
        Some(ProjectFolderWorktree {
            cwd: "/repo".to_owned(),
            ref_name: "main".to_owned(),
            // Git allows this space in a name.
            new_ref_name: Some("fix\u{a0}".to_owned()),
            base_ref_name: None,
            path: None,
        })
    );
    for refused in [
        json!({ "cwd": "/repo", "refName": "main" }),
        json!({ "cwd": "/repo", "refName": " ", "path": null }),
        json!({ "cwd": "/repo", "refName": "main", "path": "" }),
        json!({ "cwd": "/repo", "refName": "main", "newRefName": null, "path": null }),
        json!({ "cwd": "", "refName": "main", "path": null }),
    ] {
        assert_eq!(create(refused.clone()), None, "{refused}");
    }

    let remove = |payload: Value| RemoveWorktree::read(&payload);
    let force = |force: bool| {
        Some(RemoveWorktree {
            cwd: "/repo".to_owned(),
            path: "/tree".to_owned(),
            force,
        })
    };
    assert_eq!(
        remove(json!({ "cwd": "/repo", "path": "/tree" })),
        force(false)
    );
    assert_eq!(
        remove(json!({ "cwd": "/repo", "path": "/tree", "force": true })),
        force(true)
    );
    assert_eq!(
        remove(json!({ "cwd": "/repo", "path": "/tree", "force": null })),
        None
    );
    assert_eq!(
        AddRepository::read(&json!({ "threadId": "t", "repositoryPath": "  " })),
        None
    );
}

#[test]
fn a_session_that_may_not_run_commands_has_no_layout_command_run() {
    let commands = |scopes: &[&str]| {
        let scopes: Vec<_> = scopes.iter().map(|scope| (*scope).to_owned()).collect();
        project_commands_for_session(&scopes)
    };
    let permitted = ProjectCommands::Permitted;
    assert_eq!(commands(&["orchestration:operate"]), permitted);
    assert_eq!(commands(&["access:read", "terminal:operate"]), permitted);
    assert_eq!(
        commands(&["orchestration:read"]),
        ProjectCommands::RequestNotPermitted
    );
}

/// `value` with each text of `names` in its strings replaced.
#[cfg(unix)]
fn renamed(value: &Value, names: &[(String, String)]) -> Value {
    match value {
        Value::String(text) => {
            let named = |text: String, (from, to): &(String, String)| text.replace(from, to);
            Value::String(names.iter().fold(text.clone(), named))
        }
        Value::Array(entries) => entries.iter().map(|entry| renamed(entry, names)).collect(),
        Value::Object(members) => (members.iter())
            .map(|(key, member)| (key.clone(), renamed(member, names)))
            .collect(),
        other => other.clone(),
    }
}

/// Repositories are recorded as their checkouts end, which can be in any order.
#[cfg(unix)]
fn in_order(mut answer: Option<Value>) -> Option<Value> {
    let repositories = answer.as_mut()?.get_mut("repositories");
    if let Some(repositories) = repositories.and_then(Value::as_array_mut) {
        repositories.sort_by_key(|repository| repository["name"].to_string());
    }
    answer
}

// The recorded paths are POSIX ones.
#[cfg(unix)]
#[tokio::test]
async fn answers_what_node_was_recorded_to_answer() {
    let recorded = include_str!("../../../../../fixtures/golden/workspace.taskFolders/node.ndjson");
    let world = World::new();
    let multi = world.path("repos/multi");
    for name in ["api", "web"] {
        let repository = world.repository(&format!("repos/multi/{name}"));
        world.run(&repository, &["branch", "develop"]);
    }
    std::fs::create_dir_all(world.path("repos/multi/nogit")).unwrap();
    std::fs::create_dir_all(world.path("repos/norem")).unwrap();
    world.set_project(&multi, &[]).await;
    let without_record = world.path("repos/norem");
    world.set_thread_as("none", None).await;
    let norecord = Some((without_record.as_str(), "main"));
    world.set_thread_as("norecord", norecord).await;

    // The recorded folders come before the root they start with.
    let mut names = vec![
        ("<root>".to_owned(), world.root.clone()),
        ("p-multi".to_owned(), PROJECT.to_owned()),
    ];
    let permitted = || ProjectCommands::Permitted.into();
    let mut answered = 0;
    for line in recorded.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let name = case["name"].as_str().unwrap();
        match name {
            // Cloned once the folders were there.
            "add.noThread" => drop(world.repository("repos/multi/late")),
            "remove.dirty" => write(&format!("{}/api/README.md", names[0].1), "changed\n"),
            _ => {}
        }
        let payload = renamed(&case["payload"], &names);
        let answer = match case["method"].as_str().unwrap() {
            "vcs.createWorktree" => {
                let input = ProjectFolderWorktree::read(&payload).unwrap();
                create_worktree(&world.service, &input, permitted()).await
            }
            "vcs.removeWorktree" => {
                let input = RemoveWorktree::read(&payload).unwrap();
                let removed = remove_worktree(&world.service, &input, permitted()).await;
                removed.map(|removed| removed.then_some(Value::Null))
            }
            _ => {
                let input = AddRepository::read(&payload).unwrap();
                let added = add_task_folder_repository(&world.service, input).await;
                added.map(Some)
            }
        };
        if matches!(name, "folder.noNewRef" | "remove.gone") {
            // Left to the single worktree's own answer.
            assert!(matches!(answer, Ok(None)), "{name}: {answer:?}");
            continue;
        }
        if name.starts_with("folder.") {
            let made = answer.as_ref().ok().and_then(Option::as_ref);
            let path = made.unwrap()["worktree"]["path"].as_str().unwrap();
            let recorded = case["exit"]["ok"]["worktree"]["path"].as_str().unwrap();
            if name == "folder.create" {
                world.set_thread_as("one", Some((path, "feat/one"))).await;
            }
            names.insert(0, (recorded.to_owned(), path.to_owned()));
        }
        let exit = renamed(&case["exit"], &names);
        let expected = match exit.get("err") {
            Some(cause) => Err(Failure::Fail(cause["reasons"][0]["error"].clone())),
            None => Ok(Some(exit.get("ok").cloned().unwrap_or_default())),
        };
        assert_eq!(answer.map(in_order), expected.map(in_order), "{name}");
        answered += 1;
    }
    assert_eq!(answered, 13);
}
