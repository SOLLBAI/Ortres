#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::*;
#[cfg(unix)]
use ortres_protocol::{CauseReason, Exit};
#[cfg(unix)]
use std::sync::Mutex;

#[cfg(unix)]
use crate::project::project_service::test_fixture::until;
#[cfg(unix)]
use crate::server_git_workflow::testkit::vcs_state;
#[cfg(unix)]
use crate::vcs_write::{WRITE_LEASE, WRITE_RELEASE};
#[cfg(unix)]
use crate::workspace::task_folders::testkit::*;
#[cfg(unix)]
use crate::workspace::workspace_folders::TaskFolder;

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

#[cfg(unix)]
fn refused_by_node() -> Exit {
    Exit::Failure(vec![CauseReason::Die(json!("refused"))])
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
    // Recorded in one run: the folders, what was added to them, their removal. The other cases of
    // the first and the last are single worktrees.
    let recorded = [
        include_str!("../../../../../fixtures/golden/vcs.createWorktree/node.ndjson"),
        include_str!(
            "../../../../../fixtures/golden/workspace.addTaskFolderRepository/node.ndjson"
        ),
        include_str!("../../../../../fixtures/golden/vcs.removeWorktree/node.ndjson"),
    ];
    let cases = recorded.iter().flat_map(|lines| lines.lines());
    let cases = cases.map(|line| serde_json::from_str::<Value>(line).unwrap());
    let vcs = vcs_state();
    answer_as_node(&vcs, |tag, _| match tag {
        WRITE_LEASE | WRITE_RELEASE => Exit::Success(Value::Null),
        _ => refused_by_node(),
    });
    let world = World::over_server_git(&vcs);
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
    for case in cases {
        let name = case["name"].as_str().unwrap();
        match name {
            _ if name.starts_with("worktree.") => continue,
            // Cloned once the folders were there.
            "add.noThread" => drop(world.repository("repos/multi/late")),
            "folder.remove.dirty" => write(&format!("{}/api/README.md", names[0].1), "changed\n"),
            _ => {}
        }
        let payload = renamed(&case["payload"], &names);
        let answer = match case["method"].as_str().unwrap() {
            "vcs.createWorktree" => {
                let input = ProjectFolderWorktree::read(&payload).unwrap();
                create_worktree(&vcs, &world.service, &input, permitted()).await
            }
            "vcs.removeWorktree" => {
                let input = RemoveWorktree::read(&payload).unwrap();
                let removed = remove_worktree(&vcs, &world.service, &input, permitted()).await;
                removed.map(|removed| removed.then_some(Value::Null))
            }
            _ => {
                let input = AddRepository::read(&payload).unwrap();
                let added = add_task_folder_repository(&vcs, &world.service, input).await;
                added.map(Some)
            }
        };
        if matches!(name, "folder.noNewRef" | "folder.remove.gone") {
            // Left to the single worktree's own answer.
            assert!(matches!(answer, Ok(None)), "{name}: {answer:?}");
            continue;
        }
        if name.starts_with("folder.create") {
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
            Some(cause) if name == "folder.remove.dirty" => {
                let checkout = format!("{}/api", names[0].1);
                let mut error = cause["reasons"][0]["error"].clone();
                error["detail"] = json!(format!(
                    "Kept {checkout} ({}).",
                    crate::git_worktree_remove::modified_detail(&checkout)
                ));
                Err(Failure::Fail(error))
            }
            Some(cause) => Err(Failure::Fail(cause["reasons"][0]["error"].clone())),
            None => Ok(Some(exit.get("ok").cloned().unwrap_or_default())),
        };
        assert_eq!(answer.map(in_order), expected.map(in_order), "{name}");
        answered += 1;
    }
    assert_eq!(answered, 13);
}

#[cfg(unix)]
#[tokio::test]
async fn the_status_is_read_again_after_a_task_folder_is_made_or_removed() {
    let vcs = vcs_state();
    let world = World::over_server_git(&vcs);
    let shop = world.repository("shop");
    let library = world.repository("library");
    world.set_project(&shop, &[&library]).await;
    let permitted = || ProjectCommands::Permitted.into();
    let status = |cwd: &str| vcs.owner().cached_local(cwd);

    let input = ProjectFolderWorktree {
        cwd: shop.clone(),
        ref_name: "main".to_owned(),
        new_ref_name: Some("topic".to_owned()),
        base_ref_name: None,
        path: None,
    };
    let made = create_worktree(&vcs, &world.service, &input, permitted()).await;
    let made = made.unwrap().unwrap();
    let path = made["worktree"]["path"].as_str().unwrap().to_owned();
    until(|| status(&shop).is_some_and(|status| status["refName"] == "main")).await;

    let removal = RemoveWorktree {
        cwd: shop.clone(),
        path: path.clone(),
        force: false,
    };
    assert_eq!(status(&path), None);
    let removed = remove_worktree(&vcs, &world.service, &removal, permitted()).await;
    assert_eq!(removed, Ok(true));
    until(|| status(&path).is_some_and(|status| status["isRepo"] == false)).await;
}

/// The caller makes or removes a single worktree, and reads its status then. A refresh starts with
/// forgetting the refs.
#[cfg(unix)]
#[tokio::test]
async fn the_status_is_left_alone_where_the_caller_makes_or_removes_the_worktree() {
    let vcs = vcs_state();
    let world = World::over_server_git(&vcs);
    let shop = world.repository("shop");
    let library = world.repository("library");
    world.set_project(&shop, &[&library]).await;
    let permitted = || ProjectCommands::Permitted.into();
    let main = Some("main".to_owned());
    vcs.status_caches().remember_common_dir(&shop, "common");
    (vcs.status_caches()).remember_default_branch("common", main.clone());

    let input = ProjectFolderWorktree {
        cwd: shop.clone(),
        ref_name: "main".to_owned(),
        new_ref_name: None,
        base_ref_name: None,
        path: None,
    };
    let left = create_worktree(&vcs, &world.service, &input, permitted()).await;
    assert_eq!(left, Ok(None));
    let removal = RemoveWorktree {
        cwd: shop,
        path: world.path("single"),
        force: false,
    };
    let left = remove_worktree(&vcs, &world.service, &removal, permitted()).await;
    assert_eq!(left, Ok(false));
    assert_eq!(vcs.status_caches().default_branch("common"), Some(main));
}

/// Node's storage cleanup and rewinds hold this lease while they write the folder and its record.
#[cfg(unix)]
#[tokio::test]
async fn an_addition_waits_for_nodes_lease_and_is_nodes_without_it() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let web = format!("{shop}/web");
    std::fs::create_dir_all(&web).unwrap();
    world.set_project(&shop, &[]).await;
    let created = world.create("feature", Some(&[&api]), None).await;
    let root = created.task_folder.root;
    // `web` becomes a repository only after the folder linked to it.
    world.repository("shop/web");
    world.set_thread(&root, "feature").await;
    let link = format!("{root}/web");
    let input = || AddRepository {
        thread_id: THREAD.to_owned(),
        repository_path: web.clone(),
        start_from_origin: None,
    };

    let vcs = vcs_state();
    answer_as_node(&vcs, |_, _| refused_by_node());
    let refused = add_task_folder_repository(&vcs, &world.service, input()).await;
    assert_eq!(
        refused,
        Err(Failure::Fail(
            TaskFolderError {
                operation: "add-repository".to_owned(),
                detail: "Another action is still using this. Try again when it is done.".to_owned(),
                cause: None,
            }
            .to_json()
        ))
    );
    assert!(is_link(&link));
    assert_eq!(world.worktree_count(&web), 1);
    let repositories = |folder: Option<TaskFolder>| folder.unwrap().repositories.len();
    assert_eq!(repositories(world.find(&root).await), 1);

    let vcs = vcs_state();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (log, target) = (Arc::clone(&seen), link.clone());
    answer_as_node(&vcs, move |tag, payload| {
        let lock = payload["lock"].as_str().map(str::to_owned);
        let cwd = payload["cwd"].as_str().map(str::to_owned);
        let asked = (tag.to_owned(), lock, cwd, is_link(&target));
        log.lock().unwrap().push(asked);
        Exit::Success(Value::Null)
    });
    let added = add_task_folder_repository(&vcs, &world.service, input()).await;
    assert_eq!(added.unwrap()["repositories"][1]["worktreePath"], link);
    until(|| seen.lock().unwrap().len() == 2).await;
    let lease = Some("workspace".to_owned());
    assert_eq!(
        *seen.lock().unwrap(),
        [
            (WRITE_LEASE.to_owned(), lease, Some(root.clone()), true),
            (WRITE_RELEASE.to_owned(), None, None, false),
        ]
    );
    assert_eq!(repositories(world.find(&root).await), 2);
}

// The command is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn a_dropped_removal_holds_up_no_other_request() {
    let vcs = vcs_state();
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    world.set_project(&shop, &[&api]).await;
    let root = world.create("feature", None, None).await.task_folder.root;
    let (started, released) = (world.path("started"), world.path("released"));
    // It outlives the signal that ends it, as a slow Git does.
    let remove = format!(
        "trap '' TERM; echo $$ > \"{started}\"; until [ -e \"{released}\" ]; do sleep 0.05; done"
    );
    world.write_layout("true", Some(&remove));
    world.approve_layout_commands().await;
    let removal = |path: &str| RemoveWorktree {
        cwd: shop.clone(),
        path: path.to_owned(),
        force: false,
    };
    let permitted = || ProjectCommands::Permitted.into();

    let removing = tokio::spawn({
        let (vcs, service, removal) = (vcs.clone(), world.service.clone(), removal(&root));
        async move { remove_worktree(&vcs, &service, &removal, permitted()).await }
    });
    let command = || {
        std::fs::read_to_string(&started)
            .ok()?
            .trim()
            .parse::<i32>()
            .ok()
    };
    until(|| command().is_some()).await;
    let command = command().and_then(rustix::process::Pid::from_raw).unwrap();
    let runs = || rustix::process::test_kill_process(command).is_ok();
    removing.abort();
    assert!(removing.await.is_err_and(|error| error.is_cancelled()));

    let other = removal(&world.path("single"));
    let other = remove_worktree(&vcs, &world.service, &other, permitted()).await;
    assert_eq!(other, Ok(false));
    assert!(runs());

    write(&released, "");
    until(|| !runs()).await;
    // Cut short before anything of it was removed.
    assert!(world.find(&root).await.is_some());
    assert!(exists(&format!("{root}/api/README.md")));
}
