#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `TaskFolders.test.ts`, on real Git. The restores of a folder laid out by hand are in
//! `tests.rs`.

use std::sync::Arc;

#[cfg(unix)]
use futures::future::BoxFuture;
use pretty_assertions::assert_eq;
#[cfg(unix)]
use std::future::Future;
#[cfg(unix)]
use std::io::Write as _;
#[cfg(unix)]
use std::sync::Mutex;
#[cfg(unix)]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(unix)]
use tokio::sync::{Semaphore, mpsc};
#[cfg(unix)]
use tokio::task::JoinHandle;

use super::TaskFolderService;
use super::testkit::*;
use super::types::*;
use crate::layout_command_approvals::TaskFolderError;
use crate::project::project_service::test_fixture::native;
#[cfg(unix)]
use crate::workspace::restore_missing_worktree::TaskFolderCheckout;
use crate::workspace::restore_missing_worktree::{ProjectCommands, RecreateCause};
use crate::workspace::workspace_folders::{TaskFolder, TaskFolderRepository};
#[cfg(unix)]
use crate::workspace::workspace_lease::{Ending, with_workspace_lease};
use crate::worktrees_directory::{dirname, join};

fn at(base: &str, relative: &str) -> String {
    native(format!("{base}/{relative}"))
}

fn branch_of(world: &World, folder: &str) -> String {
    world.run(folder, &["symbolic-ref", "--short", "HEAD"])
}

fn branches(world: &World, folder: &str) -> Vec<String> {
    let listed = world.run(folder, &["branch", "--format=%(refname:short)"]);
    listed.lines().map(str::to_owned).collect()
}

fn copy_folder(from: &str, to: &str) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let (from, to) = (entry.path(), std::path::Path::new(to).join(name));
        if entry.file_type().unwrap().is_dir() {
            copy_folder(from.to_str().unwrap(), to.to_str().unwrap());
        } else {
            std::fs::copy(from, to).unwrap();
        }
    }
}

fn worktree_paths(task_folder: &TaskFolder) -> Vec<String> {
    (task_folder.repositories.iter())
        .map(|entry| entry.worktree_path.clone())
        .collect()
}

fn repository_paths(task_folder: &TaskFolder) -> Vec<String> {
    (task_folder.repositories.iter())
        .map(|entry| entry.repository_path.clone())
        .collect()
}

fn kept_paths(removal: &TaskFolderRemoval) -> Vec<String> {
    removal
        .kept
        .iter()
        .map(|entry| entry.path.clone())
        .collect()
}

fn entry(repository_path: &str, worktree_path: String, name: &str) -> TaskFolderRepository {
    TaskFolderRepository {
        repository_path: repository_path.to_owned(),
        worktree_path,
        name: name.to_owned(),
    }
}

fn new_worktree(cwd: &str, ref_name: &str, new_ref_name: Option<&str>) -> ProjectFolderWorktree {
    ProjectFolderWorktree {
        cwd: cwd.to_owned(),
        ref_name: ref_name.to_owned(),
        new_ref_name: new_ref_name.map(str::to_owned),
        base_ref_name: None,
        path: None,
    }
}

#[tokio::test]
async fn lays_a_plain_wrapper_out_as_links_around_its_repositories_worktrees() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/services/api");
    let web = world.repository("shop/web");
    let unpicked = world.repository("shop/unpicked");
    std::fs::create_dir_all(at(&shop, "notes")).unwrap();
    std::fs::create_dir_all(at(&shop, ".git-not")).unwrap();
    write(&at(&shop, "AGENTS.md"), "root rules\n");
    write(&at(&shop, "services/README.md"), "services\n");
    let unborn = at(&shop, "unborn");
    std::fs::create_dir_all(&unborn).unwrap();
    world.run(&unborn, &["init", "-q", "-b", "main"]);
    let notes = at(&shop, "notes");
    world
        .set_project(&shop, &[&api, &web, &unpicked, &unborn, &notes])
        .await;

    let chosen = [api.as_str(), &web, &unborn];
    let created = world.create("feature", Some(&chosen), None).await;
    let task_folder = created.task_folder;
    let root = task_folder.root.clone();

    assert_eq!(created.branch, "feature");
    let mut sorted = task_folder.clone();
    sorted.repositories.sort_by(|a, b| a.name.cmp(&b.name));
    let expected = TaskFolder {
        root: root.clone(),
        project_id: PROJECT.to_owned(),
        project_root: shop.clone(),
        anchor: shop.clone(),
        project_path: root.clone(),
        project_is_worktree: false,
        repositories: vec![
            entry(&api, at(&root, "services/api"), "api"),
            entry(&web, at(&root, "web"), "web"),
        ],
    };
    assert_eq!(sorted, expected);
    // Shared with the original, never copied.
    assert_eq!(link_target(&at(&root, "AGENTS.md")), at(&shop, "AGENTS.md"));
    assert!(is_link(&at(&root, "notes")));
    // The folder leading to a repository is real, and still shows what else it holds.
    assert!(!is_link(&at(&root, "services")));
    assert!(is_link(&at(&root, "services/README.md")));
    // A tracked repository that was not chosen is absent: a link would be the original checkout.
    assert!(!exists(&at(&root, "unpicked")));
    // So is a chosen one with no commit yet, which has nothing to branch from.
    assert!(!exists(&at(&root, "unborn")));
    assert!(!exists(&at(&root, ".git")));
    for worktree in [at(&root, "services/api"), at(&root, "web")] {
        assert_eq!(branch_of(&world, &worktree), "feature");
    }
    assert_eq!(world.find(&at(&root, "web/src")).await, Some(task_folder));

    // A file of the thread's own keeps the folder, and a folder that stays keeps its links.
    write(&at(&root, "draft.md"), "mine\n");
    world.remove(&root, false).await;
    assert_eq!(link_target(&at(&root, "AGENTS.md")), at(&shop, "AGENTS.md"));
}

#[tokio::test]
async fn keeps_a_git_project_and_its_sibling_repository_side_by_side() {
    let world = World::new();
    let ctx = world.repository("x/ctx");
    let app = world.repository("x/app");
    // A submodule comes with its repository's worktree, however that repository sets it up.
    let lib = world.repository("x/app/vendor/lib");
    write(
        &at(&app, ".gitmodules"),
        "[submodule \"lib\"]\n\tpath = vendor/lib\n",
    );
    world.set_project(&ctx, &[&app, &lib]).await;

    // Named by a client that cannot tell it apart, the submodule is left to its repository.
    let created = world.create("feature", Some(&[&app, &lib]), None).await;
    let task_folder = created.task_folder;
    let root = task_folder.root.clone();

    assert_eq!(task_folder.anchor, dirname(&ctx));
    assert_eq!(task_folder.project_path, at(&root, "ctx"));
    assert!(task_folder.project_is_worktree);
    assert_eq!(
        task_folder.repositories,
        [entry(&app, at(&root, "app"), "app")]
    );
    // `../app` from the thread's folder is the thread's own checkout of it.
    let sibling = join(&dirname(&task_folder.project_path), "app");
    assert_eq!(branch_of(&world, &sibling), "feature");
    assert_eq!(branch_of(&world, &task_folder.project_path), "feature");
    assert_eq!(world.worktree_count(&ctx), 2);
    assert_eq!(world.worktree_count(&lib), 1);

    // A file the thread left beside its checkouts keeps the folder, and the record of it.
    write(&at(&root, "notes.md"), "mine\n");
    let first = world.remove(&root, false).await;
    assert_eq!(kept_paths(&first), std::slice::from_ref(&root));
    assert!(world.find(&root).await.is_some());
    let second = world.remove(&root, true).await;
    assert_eq!(second.kept, []);
    assert!(!exists(&root));
    assert_eq!(world.find(&root).await, None);
}

#[tokio::test]
async fn gives_two_creations_on_one_branch_a_folder_each() {
    for project_is_repository in [false, true] {
        let world = World::new();
        let shop = if project_is_repository {
            world.repository("shop")
        } else {
            world.path("shop")
        };
        let api = world.repository("shop/api");
        world.set_project(&shop, &[&api]).await;

        // Git gives the branch to one of them; the other's rollback must leave that one's folder.
        let (first, second) = tokio::join!(
            world.try_create("feature", None, None),
            world.try_create("feature", None, None),
        );

        let created: Vec<_> = [first, second]
            .into_iter()
            .filter_map(Result::ok)
            .map(|created| created.task_folder)
            .collect();
        assert!(!created.is_empty(), "{project_is_repository}");
        if let [first, second] = created.as_slice() {
            assert_ne!(first.root, second.root);
        }
        for task_folder in &created {
            assert!(exists(&at(&task_folder.root, "api/README.md")));
        }
    }
}

#[tokio::test]
async fn answers_an_existing_threads_worktree_request_with_a_task_folder() {
    for project_is_repository in [true, false] {
        let world = World::new();
        let shop = if project_is_repository {
            world.repository("shop")
        } else {
            world.path("shop")
        };
        let api = world.repository("shop/api");
        let web = world.repository("web");
        world.set_project(&shop, &[&api, &web]).await;
        let request = new_worktree(&shop, "main", Some("feature"));

        let created = world
            .service
            .create_for_project_folder(&request, ProjectCommands::Permitted.into())
            .await
            .unwrap()
            .expect("a task folder");

        let task_folder = world.find(&created.path).await.expect("it is recorded");
        assert_eq!(
            created,
            CreatedWorktree {
                path: task_folder.project_path.clone(),
                ref_name: "feature".to_owned(),
            }
        );
        assert_eq!(task_folder.project_is_worktree, project_is_repository);
        let mut repositories = repository_paths(&task_folder);
        repositories.sort();
        let mut expected = [api.clone(), web.clone()];
        expected.sort();
        assert_eq!(repositories, expected);
        let mut worktrees = worktree_paths(&task_folder);
        if project_is_repository {
            worktrees.push(task_folder.project_path.clone());
        }
        for worktree in &worktrees {
            assert_eq!(branch_of(&world, worktree), "feature");
        }
        // A chosen path, an existing branch and a folder that is no project stay single worktrees.
        for single in [
            ProjectFolderWorktree {
                path: Some(world.path("elsewhere")),
                ..request.clone()
            },
            new_worktree(&shop, "main", None),
            ProjectFolderWorktree {
                cwd: web.clone(),
                ..request.clone()
            },
        ] {
            let answer = world
                .service
                .create_for_project_folder(&single, ProjectCommands::Permitted.into())
                .await
                .unwrap();
            assert_eq!(answer, None);
        }
    }
}

/// A project that ignores the clone it holds in `vendor/lib`.
fn ignoring_project(world: &World) -> (String, String) {
    let project = world.repository("p");
    write(&at(&project, ".gitignore"), "vendor/\n");
    world.run(&project, &["add", "."]);
    world.run(&project, &["commit", "-q", "-m", "ignore vendor"]);
    let lib = world.repository("p/vendor/lib");
    (project, lib)
}

#[tokio::test]
async fn puts_a_clone_the_project_ignores_inside_the_projects_worktree() {
    let world = World::new();
    let (project, lib) = ignoring_project(&world);
    world.set_project(&project, &[&lib]).await;

    let task_folder = world.create("feature", None, None).await.task_folder;

    assert_eq!(task_folder.project_path, task_folder.root);
    let clone = at(&task_folder.root, "vendor/lib");
    assert_eq!(worktree_paths(&task_folder), std::slice::from_ref(&clone));
    assert_eq!(branch_of(&world, &clone), "feature");
    assert_eq!(world.run(&task_folder.root, &["status", "--porcelain"]), "");
}

// The hook is written for `sh`.
#[cfg(unix)]
fn post_checkout(world: &World, repository: &str, script: &str) {
    let hooks = world.path("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = at(&hooks, "post-checkout");
    crate::test_program::write_program(&hook, format!("#!/bin/sh\n{script}\n"));
    world.run(repository, &["config", "core.hooksPath", &hooks]);
}

// The hook is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn creates_the_task_folder_when_the_projects_checkout_hook_already_linked_a_clone() {
    let world = World::new();
    let (project, lib) = ignoring_project(&world);
    // Like many projects with vendored clones, a new worktree links them back to the checkout.
    post_checkout(
        &world,
        &project,
        &format!("mkdir -p vendor && ln -s \"{lib}\" vendor/lib"),
    );
    world.set_project(&project, &[&lib]).await;

    world.create("feature", None, None).await;
}

// The hook is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn leaves_a_hooks_link_to_an_empty_folder_alone() {
    let world = World::new();
    let (project, lib) = ignoring_project(&world);
    let target = world.path("empty");
    std::fs::create_dir_all(&target).unwrap();
    post_checkout(
        &world,
        &project,
        &format!("mkdir -p vendor && ln -s \"{target}\" vendor/lib"),
    );
    world.set_project(&project, &[&lib]).await;

    world.create("feature", None, None).await;

    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
}

#[tokio::test]
async fn treats_a_project_folder_inside_a_larger_repository_as_plain() {
    let world = World::new();
    let big = world.repository("big");
    let pkg = at(&big, "pkg");
    let tool = world.repository("big/pkg/tool");
    write(&at(&pkg, "notes.md"), "notes\n");
    world.set_project(&pkg, &[&tool]).await;

    let task_folder = world.create("feature", None, None).await.task_folder;

    assert!(!task_folder.project_is_worktree);
    assert_eq!(task_folder.project_path, task_folder.root);
    assert!(!exists(&at(&task_folder.root, ".git")));
    assert_eq!(
        link_target(&at(&task_folder.root, "notes.md")),
        at(&pkg, "notes.md")
    );
    // The parent repository is never checked out.
    assert_eq!(world.worktree_count(&big), 1);
    assert_eq!(world.worktree_count(&tool), 2);
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn adopts_the_checkouts_a_projects_own_layout_command_makes_and_runs_its_teardown() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let web = world.repository("shop/web");
    world.set_project(&shop, &[&api, &web]).await;
    // The project checks `api` out itself, copies its build cache and leaves `web` out.
    world.write_layout(
        // A plain project's folder is no worktree, even when the command leaves a `.git` there.
        r#"mkdir -p "$T3_WORKTREE_PROJECT_PATH/cache" && git init -q "$T3_WORKTREE_PROJECT_PATH" && printf %s "$T3_WORKTREE_REPOSITORIES" > "$T3_WORKTREE_PROJECT_PATH/chosen" && git -C "$T3_PROJECT_ROOT/api" worktree add -q -b "$T3_WORKTREE_BRANCH" "$T3_WORKTREE_PROJECT_PATH/api" "$T3_WORKTREE_BASE""#,
        // Cleanup never deletes files that exist only here, so the teardown clears its own.
        Some(
            r#"touch "$T3_PROJECT_ROOT/torn-down" && rm -rf "$T3_WORKTREE_PROJECT_PATH/cache" "$T3_WORKTREE_PROJECT_PATH/chosen" "$T3_WORKTREE_PROJECT_PATH/.git""#,
        ),
    );
    world.approve_layout_commands().await;

    let task_folder = world
        .create("feature", None, Some("main"))
        .await
        .task_folder;
    let root = task_folder.root.clone();

    assert!(!task_folder.project_is_worktree);
    assert_eq!(
        task_folder.repositories,
        [entry(&api, at(&root, "api"), "api")]
    );
    assert!(exists(&at(&root, "cache")));
    assert_eq!(read(&at(&root, "chosen")), format!("{api}\n{web}"));
    assert_eq!(branch_of(&world, &at(&root, "api")), "feature");
    assert_eq!(world.worktree_count(&web), 1);

    // Storage cleanup inspects each checkout; the teardown runs once all of them may go.
    let inspect = |_: TaskFolderCheckout| {
        Box::pin(async {
            Verdict {
                keep: None,
                force: true,
            }
        }) as BoxFuture<'_, Verdict>
    };
    let input = RemoveTaskFolder {
        force: true,
        forget: true,
        project_commands: ProjectCommands::Permitted.into(),
        delete_branch: None,
        inspect: Some(&inspect),
    };
    world.service.remove(&root, input).await.unwrap();
    assert!(exists(&at(&shop, "torn-down")));
    // What the teardown left is removed as usual.
    assert_eq!(world.worktree_count(&api), 1);
    assert!(!exists(&root));
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn keeps_a_checkout_that_gained_work_while_its_folders_remove_command_waited_its_turn() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let ran = world.path("ran");
    world.set_project(&shop, &[&api]).await;
    // The project's teardown clears a checkout's drafts.
    world.write_layout(
        r#"mkdir -p "$T3_WORKTREE_PROJECT_PATH" && git -C "$T3_PROJECT_ROOT/api" worktree add -q -b "$T3_WORKTREE_BRANCH" "$T3_WORKTREE_PROJECT_PATH/api""#,
        Some(&format!(
            r#"echo "$T3_WORKTREE_ROOT" >> "{ran}"; rm -f "$T3_WORKTREE_PROJECT_PATH/api/draft.txt""#
        )),
    );
    world.approve_layout_commands().await;
    let first = world.create("first", None, None).await.task_folder;
    let second = world.create("second", None, None).await.task_folder;
    let draft = at(&second.root, "api/draft.txt");

    // The first removal's command holds the project's turn until it is let go.
    let (started_tx, mut started) = mpsc::unbounded_channel();
    let finish = Arc::new(Semaphore::new(0));
    *world.service.hooks.on_layout_command.lock().unwrap() = Some(hook({
        let finish = Arc::clone(&finish);
        move || {
            let _ = started_tx.send(());
            let finish = Arc::clone(&finish);
            async move {
                let _ = finish.acquire().await;
            }
        }
    }));
    let holding = tokio::spawn({
        let (service, root) = (Arc::clone(&world.service), first.root.clone());
        async move {
            let input = RemoveTaskFolder {
                force: true,
                forget: true,
                project_commands: ProjectCommands::Permitted.into(),
                delete_branch: None,
                inspect: None,
            };
            service.remove(&root, input).await
        }
    });
    started.recv().await.expect("the first command starts");

    // The second removal finds its checkout clean, then waits for the first one's command.
    let (inspected_tx, mut inspected) = mpsc::unbounded_channel();
    let waiting = tokio::spawn({
        let (service, root) = (Arc::clone(&world.service), second.root.clone());
        let draft = draft.clone();
        async move {
            let inspect = move |_: TaskFolderCheckout| {
                let has_draft = exists(&draft);
                let _ = inspected_tx.send(());
                Box::pin(async move {
                    Verdict {
                        keep: has_draft.then(|| "has a draft".to_owned()),
                        force: false,
                    }
                }) as BoxFuture<'_, Verdict>
            };
            let input = RemoveTaskFolder {
                force: false,
                forget: true,
                project_commands: ProjectCommands::Permitted.into(),
                delete_branch: None,
                inspect: Some(&inspect),
            };
            service.remove(&root, input).await
        }
    });
    inspected.recv().await.expect("the second is inspected");
    write(&draft, "work in progress\n");
    finish.close();

    holding.await.unwrap().unwrap();
    let removal = waiting.await.unwrap().unwrap();
    assert_eq!(read(&ran), format!("{}\n", first.root));
    assert_eq!(read(&draft), "work in progress\n");
    let kept = Kept {
        path: at(&second.root, "api"),
        reason: "has a draft".to_owned(),
    };
    assert!(removal.kept.contains(&kept), "{:?}", removal.kept);
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn leaves_a_projects_layout_commands_out_for_a_request_that_may_not_run_them() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let ran = world.path("ran");
    world.set_project(&shop, &[&api]).await;
    world.write_layout(
        &format!(
            r#"echo create >> "{ran}" && mkdir -p "$T3_WORKTREE_PROJECT_PATH" && git -C "$T3_PROJECT_ROOT/api" worktree add -q -b "$T3_WORKTREE_BRANCH" "$T3_WORKTREE_PROJECT_PATH/api""#
        ),
        Some(&format!(r#"echo remove >> "{ran}""#)),
    );
    world.approve_layout_commands().await;

    let request = new_worktree(&shop, "main", Some("feature"));
    let refused = world
        .service
        .create_for_project_folder(&request, ProjectCommands::RequestNotPermitted.into())
        .await
        .unwrap_err();
    assert!(
        refused.detail.contains("not permitted to run"),
        "{}",
        refused.detail
    );
    assert!(!exists(&ran));
    assert_eq!(world.worktree_count(&api), 1);
    assert_eq!(world.run(&api, &["branch", "--list", "feature"]), "");

    let task_folder = world.create("feature", None, None).await.task_folder;
    assert_eq!(read(&ran), "create\n");
    // A missing checkout comes back plain, and the folder goes without the project's teardown.
    std::fs::remove_dir_all(at(&task_folder.root, "api")).unwrap();
    world.run(&api, &["worktree", "prune"]);
    world
        .restore(
            &task_folder,
            "feature",
            ProjectCommands::RequestNotPermitted,
        )
        .await
        .unwrap();
    assert_eq!(world.worktree_count(&api), 2);
    let removed = world
        .service
        .remove_if_task_folder(
            &task_folder.root,
            true,
            ProjectCommands::RequestNotPermitted.into(),
        )
        .await
        .unwrap();
    assert!(removed);
    assert_eq!(read(&ran), "create\n");
    assert!(!exists(&task_folder.root));
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn removes_what_a_failed_layout_command_checked_out_and_refuses_a_checkout_it_cannot_own() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    // Not chosen, so the thread's branch name is not moved past the `feature` it has.
    let web = world.repository("shop/web");
    world.run(&web, &["branch", "feature"]);
    world.set_project(&shop, &[]).await;
    let attempt = async |command: &str| {
        world.write_layout(command, None);
        world.approve_layout_commands().await;
        let failed = world.try_create("feature", Some(&[&api]), None).await;
        failed.expect_err("the creation fails").detail
    };

    attempt(
        r#"mkdir -p "$T3_WORKTREE_PROJECT_PATH" && git -C "$T3_PROJECT_ROOT/api" worktree add -q -b "$T3_WORKTREE_BRANCH" "$T3_WORKTREE_PROJECT_PATH/api" && exit 1"#,
    )
    .await;
    assert_eq!(world.worktree_count(&api), 1);

    // A clone has no worktree registration to remove, and no thread branch to rename.
    let refused = attempt(
        r#"mkdir -p "$T3_WORKTREE_PROJECT_PATH" && git clone -q "$T3_PROJECT_ROOT/api" "$T3_WORKTREE_PROJECT_PATH/api""#,
    )
    .await;
    assert!(refused.contains("is not a Git worktree of"), "{refused}");

    // The refused checkout's folder is deleted, so its registration must go too.
    let wrong_branch = attempt(
        r#"mkdir -p "$T3_WORKTREE_PROJECT_PATH" && git -C "$T3_PROJECT_ROOT/api" worktree add -q -b other "$T3_WORKTREE_PROJECT_PATH/api""#,
    )
    .await;
    assert!(
        wrong_branch.contains("is not on the branch feature"),
        "{wrong_branch}"
    );
    assert_eq!(world.worktree_count(&api), 1);

    // A branch that was there before the command checked it out outlives the rollback.
    attempt(
        r#"mkdir -p "$T3_WORKTREE_PROJECT_PATH" && git -C "$T3_PROJECT_ROOT/web" worktree add -q "$T3_WORKTREE_PROJECT_PATH/web" "$T3_WORKTREE_BRANCH" && exit 1"#,
    )
    .await;
    assert_eq!(world.worktree_count(&web), 1);
    assert_eq!(branches(&world, &web), ["feature", "main"]);
}

// A project that is itself a linked worktree registers its worktrees in the repository it follows.
// The command is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn runs_the_layout_command_of_a_project_that_tracks_no_other_repository() {
    for linked in [false, true] {
        let world = World::new();
        let origin = world.repository(if linked { "origin" } else { "mono" });
        let mono = world.path("mono");
        if linked {
            world.run(&origin, &["worktree", "add", "-q", "-b", "dev", &mono]);
        }
        world.set_project(&mono, &[]).await;
        world.write_layout(
            r#"(git worktree add -q "$T3_WORKTREE_PROJECT_PATH" "$T3_WORKTREE_BRANCH" 2>/dev/null || git worktree add -q -b "$T3_WORKTREE_BRANCH" "$T3_WORKTREE_PROJECT_PATH") && touch "$T3_WORKTREE_PROJECT_PATH/prepared""#,
            None,
        );
        world.approve_layout_commands().await;

        let task_folder = world.create("feature", None, None).await.task_folder;

        assert!(task_folder.project_is_worktree);
        assert_eq!(task_folder.repositories, []);
        assert_eq!(branch_of(&world, &task_folder.project_path), "feature");
        let prepared = at(&task_folder.project_path, "prepared");
        assert!(exists(&prepared));

        // A folder that went missing is rebuilt by the same command, not as a bare checkout.
        std::fs::remove_dir_all(&task_folder.root).unwrap();
        world.run(&mono, &["worktree", "prune"]);
        let made = world
            .restore(&task_folder, "feature", ProjectCommands::Permitted)
            .await
            .unwrap();
        assert_eq!(made, Vec::<String>::new());
        assert!(exists(&prepared));

        world.remove(&task_folder.root, true).await;
        assert_eq!(world.worktree_count(&mono), if linked { 2 } else { 1 });
    }
}

#[tokio::test]
async fn starts_each_repository_from_the_base_branch_where_it_has_one() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let web = world.repository("shop/web");
    world.run(&api, &["checkout", "-q", "-b", "release"]);
    world.run(
        &api,
        &["commit", "-q", "--allow-empty", "-m", "release work"],
    );
    world.run(&api, &["checkout", "-q", "main"]);
    world.set_project(&shop, &[&api, &web]).await;

    let created = world.create("feature", None, Some("release")).await;
    let root = created.task_folder.root;

    let head = |cwd: &str, reference: &str| world.run(cwd, &["rev-parse", reference]);
    assert_eq!(head(&at(&root, "api"), "HEAD"), head(&api, "release"));
    assert_eq!(head(&at(&root, "web"), "HEAD"), head(&web, "main"));
    // A worktree an existing thread asks for starts its repositories from the chosen base too.
    let request = new_worktree(&shop, "release", Some("later"));
    let requested = world
        .service
        .create_for_project_folder(&request, ProjectCommands::Permitted.into())
        .await
        .unwrap()
        .expect("a task folder");
    assert_eq!(
        head(&at(&requested.path, "api"), "HEAD"),
        head(&api, "release")
    );

    // `HEAD` is what a client sends for no base: the local default branch, unpushed work and
    // all, not the remote's last-fetched one.
    let origin = world.path("web-origin.git");
    world.run(
        &world.root,
        &["clone", "-q", "--bare", &web, "web-origin.git"],
    );
    world.run(&web, &["remote", "add", "origin", &origin]);
    world.run(&web, &["fetch", "-q", "origin"]);
    world.run(&web, &["remote", "set-head", "origin", "main"]);
    world.run(&web, &["commit", "-q", "--allow-empty", "-m", "unpushed"]);
    let unset = world.create("no-base", Some(&[&web]), Some("HEAD")).await;
    assert_eq!(
        head(&at(&unset.task_folder.root, "web"), "HEAD"),
        head(&web, "main")
    );
}

#[tokio::test]
async fn gives_every_repository_one_branch_name_when_one_of_them_already_has_it() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let web = world.repository("shop/web");
    world.run(&web, &["branch", "feature"]);
    world.set_project(&shop, &[&api, &web]).await;

    let created = world.create("feature", None, None).await;
    let task_folder = created.task_folder;

    assert_eq!(created.branch, "feature-2");
    for worktree in worktree_paths(&task_folder) {
        assert_eq!(branch_of(&world, &worktree), "feature-2");
    }
    assert_eq!(branches(&world, &api), ["feature-2", "main"]);

    let rename = |new_branch: &str| RenameTaskFolderBranch {
        root: task_folder.root.clone(),
        old_branch: "feature-2".to_owned(),
        new_branch: new_branch.to_owned(),
        exact_name: false,
    };
    // Taken in `web` only, so every checkout moves past it together.
    let renamed = world.service.rename_branch(rename("feature")).await;
    assert_eq!(renamed.unwrap(), "feature-2");
    world.run(&api, &["branch", "fix-login"]);
    let renamed = world.service.rename_branch(rename("fix-login")).await;
    assert_eq!(renamed.unwrap(), "fix-login-2");
    let web_worktree = at(&task_folder.root, "web");
    assert_eq!(branch_of(&world, &web_worktree), "fix-login-2");
}

#[tokio::test]
async fn removes_what_it_created_when_one_repository_fails() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    // Git keeps its worktrees in a folder of this name, so none can be added here.
    let broken = world.repository("shop/broken");
    write(&at(&broken, ".git/worktrees"), "");
    write(&at(&shop, "AGENTS.md"), "rules\n");
    world.set_project(&shop, &[&api, &broken]).await;

    let failed = world.try_create("feature", None, None).await.unwrap_err();

    assert!(
        failed.detail.contains("broken worktree"),
        "{}",
        failed.detail
    );
    assert_eq!(world.worktree_count(&api), 1);
    assert_eq!(branches(&world, &api), ["main"]);
    let folders = join(&world.worktrees_dir, "shop");
    assert_eq!(std::fs::read_dir(folders).unwrap().count(), 0);
    assert_eq!(world.service.store().list().await.unwrap(), []);
    assert!(exists(&at(&shop, "AGENTS.md")));
}

#[tokio::test]
async fn selects_every_tracked_repository_up_to_eight_and_none_beyond() {
    let world = World::new();
    // Outside the project folder, so the stored list alone says which are tracked.
    let folders: Vec<_> = (0..9)
        .map(|index| world.repository(&format!("repos/r{index}")))
        .collect();
    let shop = world.path("shop");
    let plain = at(&shop, "notes");
    std::fs::create_dir_all(&plain).unwrap();
    let tracked = |count: usize| {
        let mut tracked: Vec<&str> = folders[..count].iter().map(String::as_str).collect();
        tracked.push(&plain);
        tracked
    };

    world.set_project(&shop, &tracked(0)).await;
    assert_eq!(world.plan(None).await.unwrap(), None);
    // A named choice is refused, not dropped, when the project has no repository left.
    let refused = world.plan(Some(&[&plain])).await.unwrap_err();
    assert!(
        refused.detail.contains("is not a Git repository"),
        "{}",
        refused.detail
    );

    world.set_project(&shop, &tracked(8)).await;
    let plan = world.plan(None).await.unwrap().expect("a plan");
    assert_eq!(plan.repositories.len(), 8);

    world.set_project(&shop, &tracked(9)).await;
    let plan = world.plan(None).await.unwrap().expect("a plan");
    assert_eq!(plan.repositories.len(), 0);
    let ninth = folders[8].as_str();
    let slashed = format!("{ninth}{}", std::path::MAIN_SEPARATOR);
    let chosen = world.plan(Some(&[ninth, &slashed])).await.unwrap();
    let chosen = chosen.expect("a plan");
    let repositories: Vec<_> = (chosen.repositories.iter())
        .map(|folder| (folder.name.as_str(), folder.path.as_str()))
        .collect();
    assert_eq!(repositories, [("r8", ninth)]);
    assert!(!chosen.project_is_repository);

    let untracked = at(&shop, "untracked");
    for (requested, detail) in [
        (&untracked, "is not a tracked folder"),
        (&plain, "is not a Git repository"),
    ] {
        let error = world.plan(Some(&[requested])).await.unwrap_err();
        assert!(error.detail.contains(detail), "{}", error.detail);
    }
}

fn add(repository_path: &str) -> AddRepository {
    AddRepository {
        thread_id: THREAD.to_owned(),
        repository_path: repository_path.to_owned(),
        start_from_origin: None,
    }
}

async fn add_to(
    service: &Arc<TaskFolderService>,
    input: AddRepository,
) -> Result<TaskFolder, TaskFolderError> {
    let requested = service.requested_addition(input).await?;
    service.add_repository(requested, ()).await
}

#[tokio::test]
async fn adds_a_repository_to_an_existing_task_folder_on_the_threads_branch() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let web = world.repository("shop/web");
    for folder in ["tools", "taken", "unborn"] {
        std::fs::create_dir_all(at(&shop, folder)).unwrap();
    }
    write(&at(&shop, "tools/run.sh"), "#!/bin/sh\n");
    world.set_project(&shop, &[]).await;
    let created = world.create("feature", Some(&[&api]), None).await;
    let root = created.task_folder.root.clone();
    assert!(is_link(&at(&root, "tools")));
    world.set_thread(&root, "feature").await;
    // `late` and `taken` become repositories only after the task folder exists.
    let late = world.repository("shop/tools/late");
    let taken = world.repository("shop/taken");

    let with_web = add_to(&world.service, add(&web)).await.unwrap();
    assert_eq!(
        worktree_paths(&with_web),
        [at(&root, "api"), at(&root, "web")]
    );
    assert_eq!(branch_of(&world, &at(&root, "web")), "feature");

    // The thread's record can lag a rename of its branch; the checkouts say which one it is.
    world.set_thread(&root, "name-before-the-rename").await;
    // The link that stood for `tools` becomes a folder: the worktree, and links to the rest.
    add_to(&world.service, add(&late)).await.unwrap();
    assert!(!is_link(&at(&root, "tools")));
    assert_eq!(
        link_target(&at(&root, "tools/run.sh")),
        at(&shop, "tools/run.sh")
    );
    assert_eq!(branch_of(&world, &at(&root, "tools/late")), "feature");
    assert_eq!(branch_of(&world, &late), "main");

    // The link to the original checkout is one this service made; a folder with files is not.
    let link = at(&root, "taken");
    // A directory link is removed as a directory on Windows.
    std::fs::remove_file(&link)
        .or_else(|_| std::fs::remove_dir(&link))
        .unwrap();
    write(&at(&root, "taken/draft.md"), "mine\n");
    let nowhere = at(&shop, "nowhere");
    for (repository_path, detail) in [
        (&taken, "already holds files"),
        (&web, "already has a worktree"),
        (&nowhere, "is not a tracked folder"),
    ] {
        let error = add_to(&world.service, add(repository_path)).await;
        let error = error.unwrap_err();
        assert!(error.detail.contains(detail), "{}", error.detail);
    }
    let found = world.find(&root).await.expect("it is recorded");
    assert_eq!(found.repositories.len(), 3);

    // A repository with no commit gets no worktree, and the link it stood behind comes back.
    let unborn = at(&shop, "unborn");
    world.run(&unborn, &["init", "-q", "-b", "main"]);
    add_to(&world.service, add(&unborn)).await.unwrap_err();
    assert_eq!(link_target(&at(&root, "unborn")), unborn);

    // A copy of a checkout Git registered elsewhere is not the thread's worktree: it is not
    // restored over, nor resumed in.
    let web_worktree = at(&root, "web");
    let moved = world.path("web-moved");
    world.run(&web, &["worktree", "move", &web_worktree, &moved]);
    copy_folder(&moved, &web_worktree);
    let found = world.find(&root).await.expect("it is recorded");
    let refused = world
        .restore(&found, "feature", ProjectCommands::Permitted)
        .await;
    let Err(RecreateCause::Other(error)) = refused else {
        panic!("the restore is refused: {refused:?}");
    };
    let detail = error["detail"].as_str().unwrap();
    assert!(detail.contains("is not a worktree of"), "{detail}");
}

#[tokio::test]
async fn keeps_a_repository_git_will_not_remove_and_removes_the_rest() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let web = world.repository("shop/web");
    write(&at(&shop, "AGENTS.md"), "rules\n");
    world.set_project(&shop, &[&api, &web]).await;
    let root = world.create("feature", None, None).await.task_folder.root;
    write(&at(&root, "api/README.md"), "uncommitted\n");

    let first = world.remove(&root, false).await;

    assert_eq!(first.removed, [at(&root, "web")]);
    assert_eq!(kept_paths(&first), [at(&root, "api")]);
    assert_eq!(read(&at(&root, "api/README.md")), "uncommitted\n");
    assert_eq!(world.worktree_count(&web), 1);
    // The folder stays, so the files it shares with the project stay reachable in it.
    assert_eq!(link_target(&at(&root, "AGENTS.md")), at(&shop, "AGENTS.md"));
    // The record now lists only what is still on disk.
    let found = world.find(&root).await.expect("it is recorded");
    assert_eq!(repository_paths(&found), std::slice::from_ref(&api));

    let second = world.remove(&root, true).await;

    assert_eq!(second.kept, []);
    assert!(!exists(&root));
    assert_eq!(world.find(&root).await, None);
    assert_eq!(world.worktree_count(&api), 1);
    // Links went; what they pointed at did not.
    assert_eq!(read(&at(&shop, "AGENTS.md")), "rules\n");
}

/// A project whose `t3.json` lays its own folder out, with a marker file per command that ran.
#[cfg(unix)]
async fn layout_project(world: &World) -> String {
    let project = world.repository("project");
    world.set_project(&project, &[]).await;
    project
}

/// Restore runs `create` again, when the branch is already there.
#[cfg(unix)]
fn write_marker_layout(world: &World, create: &str, remove: &str) {
    let (create, remove) = (world.path(create), world.path(remove));
    world.write_layout(
        &format!(
            r#"touch "{create}" && (git worktree add -q "$T3_WORKTREE_PROJECT_PATH" "$T3_WORKTREE_BRANCH" 2>/dev/null || git worktree add -q -b "$T3_WORKTREE_BRANCH" "$T3_WORKTREE_PROJECT_PATH")"#
        ),
        Some(&format!(r#"touch "{remove}""#)),
    );
}

#[cfg(unix)]
async fn create_for(
    world: &World,
    project: &str,
    branch: &str,
    commands: ProjectCommandsNow,
) -> Result<Option<CreatedWorktree>, TaskFolderError> {
    let request = new_worktree(project, "main", Some(branch));
    world
        .service
        .create_for_project_folder(&request, commands)
        .await
}

#[cfg(unix)]
fn permitted() -> ProjectCommandsNow {
    ProjectCommands::Permitted.into()
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn runs_a_projects_layout_command_only_once_its_exact_text_is_approved() {
    let world = World::new();
    let project = layout_project(&world).await;
    write_marker_layout(&world, "create-1", "remove-1");
    let ran = |name: &str| exists(&world.path(name));

    let unapproved = create_for(&world, &project, "one", permitted()).await;
    let unapproved = unapproved.unwrap_err().detail;
    for part in [
        "nobody has approved as it is written now",
        "Worktree layout in the project's settings",
    ] {
        assert!(unapproved.contains(part), "{unapproved}");
    }
    assert!(!ran("create-1"));
    assert_eq!(world.run(&project, &["branch", "--list", "one"]), "");
    assert_eq!(world.approved().await, [false, false]);

    world.approve_layout_commands().await;
    assert_eq!(world.approved().await, [true, true]);
    let created = create_for(&world, &project, "one", permitted()).await;
    assert!(created.unwrap().is_some());
    assert!(ran("create-1"));

    // New text is a new command: the approval of the old one does not carry over.
    write_marker_layout(&world, "create-2", "remove-2");
    assert_eq!(world.approved().await, [false, false]);
    let changed = create_for(&world, &project, "two", permitted()).await;
    let changed = changed.unwrap_err().detail;
    assert!(
        changed.contains("nobody has approved as it is written now"),
        "{changed}"
    );
    assert!(!ran("create-2"));

    // The old text coming back is the approved text again.
    write_marker_layout(&world, "create-1", "remove-1");
    assert_eq!(world.approved().await, [true, true]);
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn removes_and_restores_a_thread_folder_without_layout_commands_nobody_approved() {
    let world = World::new();
    let project = layout_project(&world).await;
    write_marker_layout(&world, "create-1", "remove-1");
    let ran = |name: &str| exists(&world.path(name));
    world.approve_layout_commands().await;
    let kept = create_for(&world, &project, "kept", permitted()).await;
    let kept = kept.unwrap().expect("a task folder").path;
    let gone = create_for(&world, &project, "gone", permitted()).await;
    let gone = gone.unwrap().expect("a task folder").path;
    let kept_folder = world.find(&kept).await.expect("it is recorded");
    write_marker_layout(&world, "create-2", "remove-2");

    // A missing checkout comes back plain.
    std::fs::remove_dir_all(&kept).unwrap();
    world.run(&project, &["worktree", "prune"]);
    world
        .restore(&kept_folder, "kept", ProjectCommands::Permitted)
        .await
        .unwrap();
    assert!(!ran("create-2"));
    assert_eq!(branch_of(&world, &kept), "kept");

    // The folder goes, its checkouts with it, and the project's teardown stays unrun.
    let removed = world
        .service
        .remove_if_task_folder(&gone, true, permitted())
        .await;
    assert!(removed.unwrap());
    assert!(!ran("remove-1"));
    assert!(!ran("remove-2"));
    assert!(!exists(&gone));

    // Approved as written now, both run again.
    world.approve_layout_commands().await;
    std::fs::remove_dir_all(&kept).unwrap();
    world.run(&project, &["worktree", "prune"]);
    let made = world
        .restore(&kept_folder, "kept", ProjectCommands::Permitted)
        .await
        .unwrap();
    assert_eq!(made, Vec::<String>::new());
    assert!(ran("create-2"));
    world.remove(&kept_folder.root, true).await;
    assert!(ran("remove-2"));
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn leaves_an_approved_layout_command_unrun_for_an_agent_below_full_access() {
    let world = World::new();
    let project = layout_project(&world).await;
    write_marker_layout(&world, "create-1", "remove-1");
    world.approve_layout_commands().await;

    let below = ProjectCommands::AgentBelowFullAccess.into();
    let refused = create_for(&world, &project, "one", below).await;
    let refused = refused.unwrap_err().detail;
    assert!(
        refused.contains("only have run from a thread in Full access"),
        "{refused}"
    );
    assert!(!exists(&world.path("create-1")));
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn leaves_the_remove_command_unrun_for_a_folder_whose_create_command_never_started() {
    let world = World::new();
    let project = layout_project(&world).await;
    write_marker_layout(&world, "create-1", "remove-1");
    world.approve_layout_commands().await;

    // The record outlives the failed creation.
    *world.service.hooks.forget_error.lock().unwrap() = Some(TaskFolderError {
        operation: "read".to_owned(),
        detail: "Could not read task folders.".to_owned(),
        cause: None,
    });
    let below = ProjectCommands::AgentBelowFullAccess.into();
    create_for(&world, &project, "one", below)
        .await
        .unwrap_err();
    *world.service.hooks.forget_error.lock().unwrap() = None;
    let left = world.service.store().list().await.unwrap();
    let left = left.first().expect("the record is left");

    // Whoever cleans up after the failed creation may run the project's commands by now.
    world.remove(&left.root, true).await;
    assert!(!exists(&world.path("remove-1")));
    assert!(!exists(&world.path("create-1")));
}

#[cfg(unix)]
fn spawn_create(
    world: &World,
    project: &str,
    branch: &str,
    commands: ProjectCommandsNow,
) -> JoinHandle<Result<Option<CreatedWorktree>, TaskFolderError>> {
    let service = Arc::clone(&world.service);
    let request = new_worktree(project, "main", Some(branch));
    tokio::spawn(async move { service.create_for_project_folder(&request, commands).await })
}

/// The first request's command holds the project's turn; the second, for branch `two`, is cleared
/// when it asks, then waits, and `meanwhile` runs during that wait. The second request's outcome.
#[cfg(unix)]
async fn after_waiting_its_turn(
    world: &World,
    project: &str,
    second: ProjectCommandsNow,
    meanwhile: impl Future<Output = ()>,
) -> Result<Option<CreatedWorktree>, TaskFolderError> {
    let (started_tx, mut started) = mpsc::unbounded_channel();
    let (read_tx, mut approval_read) = mpsc::unbounded_channel();
    let finish = Arc::new(Semaphore::new(0));
    *world.service.hooks.on_layout_command.lock().unwrap() = Some(hook({
        let finish = Arc::clone(&finish);
        move || {
            let _ = started_tx.send(());
            let finish = Arc::clone(&finish);
            async move {
                let _ = finish.acquire().await;
            }
        }
    }));
    *world.service.hooks.on_approval_read.lock().unwrap() = Some(hook(move || {
        let _ = read_tx.send(());
        async {}
    }));

    let holding = spawn_create(world, project, "one", permitted());
    started.recv().await.expect("the first command starts");
    while approval_read.try_recv().is_ok() {}
    let waiting = spawn_create(world, project, "two", second);
    approval_read.recv().await.expect("the second asks");
    meanwhile.await;
    finish.close();

    assert!(holding.await.unwrap().unwrap().is_some());
    waiting.await.unwrap()
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn leaves_a_layout_command_unrun_when_its_approval_is_withdrawn_while_it_waits_its_turn() {
    let world = World::new();
    let project = layout_project(&world).await;
    write_marker_layout(&world, "create-1", "remove-1");
    world.approve_layout_commands().await;

    let revoke = world.revoke_create_command();
    let second = after_waiting_its_turn(&world, &project, permitted(), revoke).await;

    let refused = second.unwrap_err().detail;
    assert!(
        refused.contains("nobody has approved as it is written now"),
        "{refused}"
    );
    // Only the first one's command ran: the second made no branch.
    assert_eq!(world.run(&project, &["branch", "--list", "two"]), "");
    // Nothing was laid out for the second, so the project's teardown has nothing to undo.
    assert!(!exists(&world.path("remove-1")));
}

#[cfg(unix)]
fn asked(asker: &Arc<Mutex<ProjectCommands>>) -> ProjectCommandsNow {
    let asker = Arc::clone(asker);
    ProjectCommandsNow::Asked(Arc::new(move || {
        let now = *asker.lock().unwrap();
        Box::pin(async move { now }) as BoxFuture<'static, ProjectCommands>
    }))
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn leaves_a_layout_command_unrun_when_the_thread_leaves_full_access_while_it_waits() {
    let world = World::new();
    let project = layout_project(&world).await;
    write_marker_layout(&world, "create-1", "remove-1");
    world.approve_layout_commands().await;
    let asker = Arc::new(Mutex::new(ProjectCommands::Permitted));

    let leave = async {
        *asker.lock().unwrap() = ProjectCommands::AgentBelowFullAccess;
    };
    let second = after_waiting_its_turn(&world, &project, asked(&asker), leave).await;

    let refused = second.unwrap_err().detail;
    assert!(
        refused.contains("only have run from a thread in Full access"),
        "{refused}"
    );
    assert_eq!(world.run(&project, &["branch", "--list", "two"]), "");
}

// The command is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn keeps_a_branch_that_appeared_while_a_layout_command_waited_its_turn_when_it_fails() {
    let world = World::new();
    let project = layout_project(&world).await;
    // Lays out the first request's folder and fails for any other branch.
    world.write_layout(
        r#"[ "$T3_WORKTREE_BRANCH" = one ] && git worktree add -q -b one "$T3_WORKTREE_PROJECT_PATH""#,
        None,
    );
    world.approve_layout_commands().await;

    let appear = async {
        world.run(&project, &["branch", "two"]);
    };
    let second = after_waiting_its_turn(&world, &project, permitted(), appear).await;

    let failed = second.unwrap_err().detail;
    assert!(
        failed.contains("worktree layout command failed"),
        "{failed}"
    );
    let listed = world.run(&project, &["branch", "--list", "two"]);
    assert!(listed.contains("two"), "{listed}");
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn leaves_a_layout_command_unrun_when_what_cleared_it_changes_while_branches_are_listed() {
    for (leaves_full_access, detail) in [
        (false, "nobody has approved as it is written now"),
        (true, "only have run from a thread in Full access"),
    ] {
        let world = World::new();
        let project = layout_project(&world).await;
        write_marker_layout(&world, "create-1", "remove-1");
        world.approve_layout_commands().await;
        let asker = Arc::new(Mutex::new(ProjectCommands::Permitted));
        // The second listing is the one made when the command's turn has come.
        let listings = Arc::new(AtomicUsize::new(0));
        *world.workflow.on_branch_listing.lock().unwrap() = Some(hook({
            let (asker, listings) = (Arc::clone(&asker), Arc::clone(&listings));
            let sql = world.sql.clone();
            move || {
                let second = listings.fetch_add(1, Ordering::SeqCst) == 1;
                let (asker, sql) = (Arc::clone(&asker), sql.clone());
                async move {
                    if !second {
                        return;
                    }
                    if leaves_full_access {
                        *asker.lock().unwrap() = ProjectCommands::AgentBelowFullAccess;
                    } else {
                        revoke_create_command(sql).await;
                    }
                }
            }
        }));

        let refused = create_for(&world, &project, "one", asked(&asker)).await;
        let refused = refused.unwrap_err().detail;

        assert_eq!(listings.load(Ordering::SeqCst), 2);
        assert!(refused.contains(detail), "{refused}");
        assert!(!exists(&world.path("create-1")));
        // Nothing was laid out, so the project's teardown has nothing to undo.
        assert!(!exists(&world.path("remove-1")));
        assert_eq!(world.run(&project, &["branch", "--list", "one"]), "");
    }
}

// The commands are written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn leaves_an_approved_layout_command_unrun_when_policy_turns_layout_commands_off() {
    let world = World::with_policy(Some("Example Corp"));
    let project = layout_project(&world).await;
    write_marker_layout(&world, "create-1", "remove-1");
    world.approve_layout_commands().await;

    let refused = create_for(&world, &project, "one", permitted()).await;
    let refused = refused.unwrap_err().detail;
    assert!(
        refused.contains("Example Corp's policy does not allow project worktree layout commands."),
        "{refused}"
    );
    assert!(!exists(&world.path("create-1")));
}

/// A script that says it started and then hangs, through two fifos.
#[cfg(unix)]
struct Hanging {
    started: String,
    block: String,
}

#[cfg(unix)]
impl Hanging {
    fn new(world: &World) -> Self {
        let hanging = Self {
            started: world.path("started"),
            block: world.path("block"),
        };
        let made = std::process::Command::new("mkfifo")
            .args([&hanging.started, &hanging.block])
            .status()
            .unwrap();
        assert!(made.success());
        hanging
    }

    /// In a post-checkout hook of the repository.
    fn checkout(world: &World, repository: &str) -> Self {
        let hanging = Self::new(world);
        post_checkout(world, repository, &hanging.script());
        hanging
    }

    fn script(&self) -> String {
        format!(
            "echo started > \"{}\"\nread line < \"{}\"",
            self.started, self.block
        )
    }

    /// Aborts `work` once it hangs in the script, and waits for its rollback: the lease held
    /// around the work is given up only once that has ended.
    async fn abort<T: Send + 'static>(
        &self,
        world: &World,
        work: impl Future<Output = T> + Send + 'static,
    ) -> std::fs::File {
        let lease = self.abort_only(world, work).await;
        // A checkout is not cut short, so its hook ends first; opening both ways never blocks.
        let mut block = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.block)
            .unwrap();
        block.write_all(b"go\n").unwrap();
        with_workspace_lease(&lease, async {}).await;
        block
    }

    /// `abort` for a script the rollback has to end: it is never told to go on, since it could do
    /// so before it is ended.
    async fn abort_ending_script<T: Send + 'static>(
        &self,
        world: &World,
        work: impl Future<Output = T> + Send + 'static,
    ) {
        let lease = self.abort_only(world, work).await;
        tokio::time::timeout(
            std::time::Duration::from_secs(60),
            with_workspace_lease(&lease, async {}),
        )
        .await
        .expect("the script is ended");
    }

    /// Answers the lease that is held until the rollback has ended.
    async fn abort_only<T: Send + 'static>(
        &self,
        world: &World,
        work: impl Future<Output = T> + Send + 'static,
    ) -> String {
        let lease = world.path("abort-lease");
        let mut running = tokio::spawn({
            let lease = lease.clone();
            async move { with_workspace_lease(&lease, work).await }
        });
        let started = self.started.clone();
        let hung = tokio::task::spawn_blocking(move || read(&started));
        tokio::select! {
            line = hung => assert_eq!(line.unwrap(), "started\n"),
            _ = &mut running => {
                // Lets the blocked reader go before the test fails.
                std::fs::write(&self.started, "").unwrap();
                panic!("the work ended without running the script");
            }
        }
        running.abort();
        assert!(running.await.is_err_and(|error| error.is_cancelled()));
        lease
    }
}

// The hook is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn a_dropped_creation_leaves_no_folder_worktree_branch_or_record() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    world.set_project(&shop, &[&api]).await;
    let hanging = Hanging::checkout(&world, &api);
    let plan = world.plan(None).await.unwrap().expect("a plan");
    let input = CreateTaskFolder {
        plan,
        branch: "feature".to_owned(),
        project_start: BranchStart {
            ref_name: "main".to_owned(),
            base_ref_name: "main".to_owned(),
        },
        base_branch: None,
        start_from_origin: false,
        project_commands: permitted(),
        project_progress: None,
        on_claimed: None,
        on_repository: None,
    };
    let service = Arc::clone(&world.service);

    let _block = hanging
        .abort(&world, async move { service.create(input).await })
        .await;

    let folders = join(&world.worktrees_dir, "shop");
    let left = std::fs::read_dir(folders).map_or(0, Iterator::count);
    assert_eq!(left, 0);
    assert_eq!(world.worktree_count(&api), 1);
    assert_eq!(branches(&world, &api), ["main"]);
    assert_eq!(world.service.store().list().await.unwrap(), []);
}

// The hook is written for `sh`.
#[cfg(unix)]
#[tokio::test]
async fn a_dropped_add_repository_puts_the_link_back() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let web = at(&shop, "web");
    std::fs::create_dir_all(&web).unwrap();
    world.set_project(&shop, &[]).await;
    let created = world.create("feature", Some(&[&api]), None).await;
    let root = created.task_folder.root;
    // `web` becomes a repository only after the folder linked to it.
    let link = at(&root, "web");
    assert!(is_link(&link));
    world.repository("shop/web");
    world.set_thread(&root, "feature").await;
    let hanging = Hanging::checkout(&world, &web);
    let service = Arc::clone(&world.service);
    let input = add(&web);

    let _block = hanging
        .abort(&world, async move { add_to(&service, input).await })
        .await;

    assert_eq!(link_target(&link), web);
    assert_eq!(world.worktree_count(&web), 1);
    let found = world.find(&root).await.expect("it is recorded");
    assert_eq!(repository_paths(&found), [api]);
}

// Not a case of `TaskFolders.test.ts`.
#[cfg(unix)]
#[tokio::test]
async fn a_rename_that_fails_in_the_second_repository_puts_the_old_name_back_in_the_first() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let web = world.repository("shop/web");
    world.set_project(&shop, &[&api, &web]).await;
    let task_folder = world.create("feature", None, None).await.task_folder;
    let second = &task_folder.repositories[1].repository_path;
    // A held ref lock makes Git refuse the rename there, after the first one went through.
    write(&at(second, ".git/refs/heads/renamed.lock"), "");

    let input = RenameTaskFolderBranch {
        root: task_folder.root.clone(),
        old_branch: "feature".to_owned(),
        new_branch: "renamed".to_owned(),
        exact_name: false,
    };
    world.service.rename_branch(input).await.unwrap_err();

    for worktree in worktree_paths(&task_folder) {
        assert_eq!(branch_of(&world, &worktree), "feature");
    }
}

// Not a case of `TaskFolders.test.ts`.
#[cfg(unix)]
#[tokio::test]
async fn a_creation_dropped_during_its_layout_command_ends_the_command_and_undoes_its_work() {
    let world = World::new();
    let project = layout_project(&world).await;
    let hanging = Hanging::new(&world);
    let (torn_down, went_on) = (world.path("torn-down"), world.path("went-on"));
    let create = format!(
        "git worktree add -q -b \"$T3_WORKTREE_BRANCH\" \"$T3_WORKTREE_PROJECT_PATH\"\n{}\ntouch \"{went_on}\"",
        hanging.script()
    );
    world.write_layout(&create, Some(&format!("touch \"{torn_down}\"")));
    world.approve_layout_commands().await;
    let service = Arc::clone(&world.service);
    let request = new_worktree(&project, "main", Some("one"));

    hanging
        .abort_ending_script(&world, async move {
            (service.create_for_project_folder(&request, permitted())).await
        })
        .await;

    assert!(!exists(&went_on));
    // The command had started, so the project's own teardown is run.
    assert!(exists(&torn_down));
    assert_eq!(world.worktree_count(&project), 1);
    assert_eq!(branches(&world, &project), ["main"]);
    assert_eq!(world.service.store().list().await.unwrap(), []);
}

// Not a case of `TaskFolders.test.ts`.
#[cfg(unix)]
#[tokio::test]
async fn a_server_that_stops_waits_until_a_running_creation_is_put_back() {
    let mut world = World::new();
    let ending: &'static Ending = Box::leak(Box::default());
    Arc::get_mut(&mut world.service).unwrap().ending = ending;
    let project = layout_project(&world).await;
    let hanging = Hanging::new(&world);
    let create = format!(
        "git worktree add -q -b \"$T3_WORKTREE_BRANCH\" \"$T3_WORKTREE_PROJECT_PATH\"\n{}",
        hanging.script()
    );
    world.write_layout(&create, None);
    world.approve_layout_commands().await;
    let request = new_worktree(&project, "main", Some("one"));
    let creation = || {
        let (service, request) = (Arc::clone(&world.service), request.clone());
        async move { (service.create_for_project_folder(&request, permitted())).await }
    };

    // Its caller still waits.
    let running = tokio::spawn(creation());
    let started = hanging.started.clone();
    let hung = tokio::task::spawn_blocking(move || read(&started)).await;
    assert_eq!(hung.unwrap(), "started\n");
    assert!(ending.close(std::time::Duration::from_secs(30)).await);

    assert_eq!(world.worktree_count(&project), 1);
    assert_eq!(branches(&world, &project), ["main"]);
    assert_eq!(world.service.store().list().await.unwrap(), []);
    running.await.unwrap().unwrap_err();
    // Nothing new is started, with or without a command.
    std::fs::remove_file(at(&project, "t3.json")).unwrap();
    let library = world.repository("library");
    world.set_project(&project, &[&library]).await;
    world.try_create("two", None, None).await.unwrap_err();
    assert_eq!(world.service.store().list().await.unwrap(), []);
    assert_eq!(branches(&world, &library), ["main"]);
}

// Not a case of `TaskFolders.test.ts`.
#[cfg(unix)]
#[tokio::test]
async fn a_checkout_the_rollback_cannot_remove_stays_recorded_and_the_rest_goes() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let web = world.repository("shop/web");
    world.set_project(&shop, &[&api, &web]).await;
    // Git removes no locked worktree, not even by force. The driver holds its own lock while it
    // adds one, so the hook puts another in its place.
    let relock = "git worktree unlock \"$PWD\" && git worktree lock --reason held \"$PWD\"";
    post_checkout(&world, &api, relock);
    // A held ref lock makes Git refuse the branch there.
    write(&at(&web, ".git/refs/heads/feature.lock"), "");

    let failed = world.try_create("feature", None, None).await.unwrap_err();

    // The failure is the creation's, not the rollback's.
    assert!(
        (failed.detail).starts_with("Could not create the web worktree: "),
        "{}",
        failed.detail
    );
    let left = world.service.store().list().await.unwrap();
    let [left] = left.as_slice() else {
        panic!("one record is left: {left:?}");
    };
    assert_eq!(repository_paths(left), [api.as_str()]);
    let worktree = &left.repositories[0].worktree_path;
    assert_eq!(branch_of(&world, worktree), "feature");
    assert_eq!(world.worktree_count(&web), 1);
    assert_eq!(branches(&world, &web), ["main"]);

    world.run(&api, &["worktree", "unlock", worktree]);
    let removal = world.remove(&left.root, true).await;
    assert_eq!(removal.kept, []);
    assert!(!exists(&left.root));
    assert_eq!(world.service.store().list().await.unwrap(), []);
}

// Not a case of `TaskFolders.test.ts`.
#[tokio::test]
async fn two_repositories_added_at_once_are_both_recorded_and_one_added_twice_is_once() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let web = world.repository("shop/web");
    let docs = world.repository("shop/docs");
    world.set_project(&shop, &[&api, &web, &docs]).await;
    let created = world.create("feature", Some(&[&api]), None).await;
    let root = created.task_folder.root;
    world.set_thread(&root, "feature").await;

    let service = &world.service;
    let (first, second) = tokio::join!(add_to(service, add(&web)), add_to(service, add(&docs)));
    first.unwrap();
    second.unwrap();
    let found = world.find(&root).await.expect("it is recorded");
    let mut recorded = repository_paths(&found);
    recorded.sort();
    assert_eq!(recorded, [api, docs, web]);
    for worktree in worktree_paths(&found) {
        assert_eq!(branch_of(&world, &worktree), "feature");
    }

    let late = world.repository("shop/late");
    let answers = tokio::join!(add_to(service, add(&late)), add_to(service, add(&late)));
    let refused = match answers {
        (Ok(_), Err(refused)) | (Err(refused), Ok(_)) => refused.detail,
        answers => panic!("one of them is refused: {answers:?}"),
    };
    assert!(refused.contains("already has a worktree"), "{refused}");
    assert_eq!(world.worktree_count(&late), 2);
}

/// How Node words a folder that cannot be read.
fn unreadable(reason: &str, folder: &str, errno: &str) -> serde_json::Value {
    serde_json::json!({
        "name": "PlatformError",
        "message": format!("{reason}: FileSystem.readDirectory ({folder})"),
        "cause": { "name": "Error", "message": format!("{errno}, scandir '{folder}'") },
    })
}

// Not a case of `TaskFolders.test.ts`.
#[tokio::test]
async fn a_project_folder_that_is_gone_is_named_in_the_error() {
    let world = World::new();
    let shop = world.path("shop");
    write(&at(&shop, "AGENTS.md"), "rules\n");
    let api = world.repository("api");
    world.set_project(&shop, &[&api]).await;
    let task_folder = world.create("one", None, None).await.task_folder;
    let plan = world.plan(None).await.unwrap().expect("a plan");
    std::fs::remove_dir_all(&shop).unwrap();
    std::fs::remove_dir_all(&task_folder.project_path).unwrap();
    let cause = unreadable("NotFound", &shop, "ENOENT: no such file or directory");
    let told = cause["message"].as_str().unwrap().to_owned();

    let input = CreateTaskFolder {
        plan,
        branch: "two".to_owned(),
        project_start: BranchStart {
            ref_name: "main".to_owned(),
            base_ref_name: "main".to_owned(),
        },
        base_branch: None,
        start_from_origin: false,
        project_commands: ProjectCommands::Permitted.into(),
        project_progress: None,
        on_claimed: None,
        on_repository: None,
    };
    let failed = world.service.create(input).await.unwrap_err();
    assert_eq!(failed.operation, "create");
    assert_eq!(
        failed.detail,
        format!("Could not create the worktrees: {told}")
    );
    assert_eq!(failed.cause.as_ref(), Some(&cause));

    let restored = world
        .restore(&task_folder, "one", ProjectCommands::Permitted)
        .await;
    let Err(RecreateCause::Other(error)) = restored else {
        panic!("the restore fails: {restored:?}");
    };
    assert_eq!(
        error["detail"],
        format!("Could not restore the worktrees: {told}")
    );
    assert_eq!(error["cause"], cause);
}

// Not a case of `TaskFolders.test.ts`.
#[cfg(unix)]
#[tokio::test]
async fn a_linked_folder_nobody_may_read_is_named_in_the_error() {
    use std::os::unix::fs::PermissionsExt;

    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    let tools = at(&shop, "tools");
    write(&at(&tools, "run.sh"), "#!/bin/sh\n");
    world.set_project(&shop, &[&api]).await;
    let root = world.create("feature", None, None).await.task_folder.root;
    world.set_thread(&root, "feature").await;
    let late = world.repository("shop/tools/late");
    world.set_project(&shop, &[&api, &late]).await;

    // Its entries can be reached, not listed.
    std::fs::set_permissions(&tools, PermissionsExt::from_mode(0o300)).unwrap();
    let failed = add_to(&world.service, add(&late)).await.unwrap_err();
    std::fs::set_permissions(&tools, PermissionsExt::from_mode(0o755)).unwrap();

    let cause = unreadable("PermissionDenied", &tools, "EACCES: permission denied");
    let told = cause["message"].as_str().unwrap();
    assert_eq!(
        failed.detail,
        format!("Could not prepare the folder: {told}")
    );
    assert_eq!(failed.cause, Some(cause));
}

// Not a case of `TaskFolders.test.ts`.
#[tokio::test]
async fn a_path_that_cannot_be_resolved_is_looked_up_by_what_holds_it() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    world.set_project(&shop, &[&api]).await;
    let root = world.create("feature", None, None).await.task_folder.root;

    // Nothing is below a file, which the system tells apart from a name that is missing.
    let below = |folder: &str| at(folder, "README.md/below");
    assert_eq!(world.find(&below(&api)).await, None);
    let found = world.find(&below(&at(&root, "api"))).await;
    assert_eq!(found.expect("it is found").root, root);
}

// Not a case of `TaskFolders.test.ts`.
#[cfg(unix)]
#[tokio::test]
async fn a_folder_recorded_behind_a_link_is_found_by_its_name_once_the_link_leads_elsewhere() {
    let world = World::new();
    let shop = world.path("shop");
    let api = world.repository("shop/api");
    world.set_project(&shop, &[&api]).await;
    let mut task_folder = world.create("feature", None, None).await.task_folder;
    let link = world.path("link");
    let lead_to = |folder: &str| {
        let folder = world.path(folder);
        std::fs::create_dir_all(at(&folder, "feature/api")).unwrap();
        std::os::unix::fs::symlink(folder, &link).unwrap();
    };

    lead_to("before");
    task_folder.root = at(&link, "feature");
    world.service.store().put(&task_folder).await.unwrap();
    std::fs::remove_file(&link).unwrap();
    lead_to("after");

    let by_name = world.find(&at(&task_folder.root, "api")).await;
    assert_eq!(by_name.expect("it is found").root, task_folder.root);
    let where_it_was = world.find(&world.path("before/feature/api")).await;
    assert_eq!(where_it_was.expect("it is found").root, task_folder.root);
    let where_it_is = world.find(&world.path("after/feature/api")).await;
    assert_eq!(where_it_is, None);
}
