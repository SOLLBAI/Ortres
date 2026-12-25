#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Port of `apps/server/src/project/ProjectService.test.ts`.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU32, Ordering};

use ortres_orchestration::event_sink::write_effect::WriteWithEffectsInput;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::super::project_enrichment_service::FaviconResolver;
use super::super::project_favicon_resolver::{
    FaviconCause, FaviconOperation, ProjectFaviconResolutionError, ProjectFaviconResolver,
};
use super::super::t3_project_file_loader;
use super::test_fixture::*;
use super::*;

fn create_input(key: &str, project_id: &str, title: &str, root: &str) -> ProjectCreateInput {
    ProjectCreateInput {
        command_id: format!("command:{key}"),
        project_id: project_id.to_owned(),
        title: title.to_owned(),
        workspace_root: root.to_owned(),
        ..Default::default()
    }
}

fn update_input(key: &str, project_id: &str) -> ProjectUpdateInput {
    ProjectUpdateInput {
        command_id: format!("command:{key}"),
        project_id: project_id.to_owned(),
        ..Default::default()
    }
}

fn delete_input(key: &str, project_id: &str) -> ProjectDeleteInput {
    ProjectDeleteInput {
        command_id: format!("command:{key}"),
        project_id: project_id.to_owned(),
        force: None,
    }
}

fn script(id: &str, name: &str, command: &str, icon: &str) -> ProjectScript {
    ProjectScript {
        id: id.to_owned(),
        name: name.to_owned(),
        command: command.to_owned(),
        icon: icon.to_owned(),
        run_on_worktree_create: false,
        run_on_settle: None,
        stop_on_settle: None,
        r#async: None,
        preview_url: None,
        auto_open_preview: None,
    }
}

fn folder(path: impl Into<String>) -> ProjectTrackedFolder {
    ProjectTrackedFolder {
        path: path.into(),
        name: "Folder".to_owned(),
        discovered: None,
    }
}

async fn existing(service: &ProjectService, project_id: &str) -> Project {
    let project = service.get_by_id(project_id, false).await.unwrap();
    project.expect("the project exists")
}

async fn wait_for_project(
    fixture: &Fixture,
    service: &ProjectService,
    project_id: &str,
    predicate: impl Fn(&Project) -> bool,
) -> Project {
    let mut changes = fixture.deps.project_enrichment.subscribe_changes();
    loop {
        let project = existing(service, project_id).await;
        if predicate(&project) {
            return project;
        }
        changes.take().await.expect("the enrichment runs");
    }
}

fn ids(projects: &[Project]) -> Vec<&str> {
    projects.iter().map(|project| project.id.as_str()).collect()
}

#[tokio::test]
async fn resolves_only_the_requested_active_project_page_in_creation_order() {
    let inspected = Arc::new(Mutex::new(BTreeSet::new()));
    let note = |inspected: &Arc<Mutex<BTreeSet<String>>>| {
        let inspected = Arc::clone(inspected);
        move |root: &str| {
            inspected.lock().unwrap().insert(root.to_owned());
        }
    };
    let (identified, iconed) = (note(&inspected), note(&inspected));
    let fixture = Fixture::with_metadata(
        Arc::new(Repositories(Box::new(move |root| {
            identified(root);
            identity(format!("example.test{root}"), root)
        }))),
        Arc::new(Icons(Box::new(move |root| {
            iconed(root);
            Ok(None)
        }))),
    );
    let service = fixture.service();
    let enrichment = &fixture.deps.project_enrichment;
    let mut changes = enrichment.subscribe_changes();
    for index in 0..6 {
        let deleted_at = if index == 1 {
            "'2026-10-02T00:00:00.000Z'"
        } else {
            "NULL"
        };
        fixture
            .execute(&format!(
                "INSERT INTO projection_projects
                   (project_id, title, workspace_root, scripts_json, created_at, updated_at,
                    deleted_at, auto_pull)
                 VALUES ('page:{index}', 'Project {index}', '/work/page-{index}', '[]',
                   '2026-10-01T00:00:00.000Z', '2026-10-01T00:00:00.000Z', {deleted_at}, 0)"
            ))
            .await;
    }
    let first = service.list_page(0, 2).await.unwrap();
    assert_eq!(ids(&first.projects), ["page:0", "page:2"]);
    assert_eq!(first.next_cursor, Some(2));
    let keys: Vec<_> = (first.projects.iter())
        .map(|project| &project.repository_identity.as_ref().unwrap()["canonicalKey"])
        .collect();
    assert_eq!(
        keys,
        ["example.test/work/page-0", "example.test/work/page-2"]
    );
    // A sentinel queued after the page lets the enrichment workers finish
    // earlier requests before checking which workspaces were inspected.
    enrichment.request("/work/page-sentinel");
    while changes.take().await.unwrap().workspace_root != "/work/page-sentinel" {}
    let expected = ["/work/page-0", "/work/page-2", "/work/page-sentinel"];
    assert_eq!(
        *inspected.lock().unwrap(),
        BTreeSet::from(expected.map(str::to_owned))
    );
    let second = service.list_page(2, 2).await.unwrap();
    assert_eq!(ids(&second.projects), ["page:3", "page:4"]);
    assert_eq!(second.next_cursor, Some(4));
    let last = service.list_page(4, 2).await.unwrap();
    assert_eq!(ids(&last.projects), ["page:5"]);
    assert_eq!(last.next_cursor, None);
    assert!(!inspected.lock().unwrap().contains("/work/page-1"));
    let nothing = ProjectPage {
        projects: Vec::new(),
        next_cursor: None,
    };
    assert_eq!(service.list_page(99, 2).await.unwrap(), nothing);
}

#[tokio::test]
async fn creates_updates_resolves_snapshots_and_soft_deletes_projects() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let project_id = "project:service-test";
    fixture.set_time("2026-06-20T10:00:00.000Z");

    let created = service
        .create(ProjectCreateInput {
            scripts: Some(vec![ProjectScript {
                run_on_worktree_create: true,
                ..script("setup", "Setup", "vp install", "configure")
            }]),
            ..create_input("project:create", project_id, "Project", "/work/project/")
        })
        .await
        .unwrap();
    assert_eq!(created.workspace_root, "/work/project");
    assert_eq!(created.repository_identity, None);
    assert_eq!(created.favicon_path, None);
    assert_eq!(created.created_at, "2026-06-20T10:00:00.000Z");

    let hydrated = wait_for_project(&fixture, &service, project_id, |project| {
        project.repository_identity.is_some() && project.favicon_path.is_some()
    })
    .await;
    assert_eq!(
        hydrated.repository_identity.unwrap()["canonicalKey"],
        "github.com/t3tools/project"
    );
    let icon = Some("/work/project/favicon.svg".to_owned());
    assert_eq!(hydrated.favicon_path, icon);

    let fox = ProjectIconOverride::Emoji {
        emoji: "🦊".to_owned(),
    };
    let updated = service
        .update(ProjectUpdateInput {
            title: Some("Renamed".to_owned()),
            auto_pull: Some(true),
            project_icon: Some(Some(fox.clone())),
            favicon_path: Some(Some("/work/project/custom.svg".to_owned())),
            default_thread_env_mode: Some(Some("worktree".to_owned())),
            ..update_input("project:update", project_id)
        })
        .await
        .unwrap();
    assert_eq!(updated.title, "Renamed");
    assert_eq!(updated.created_at, created.created_at);
    assert!(updated.auto_pull);
    assert_eq!(updated.project_icon, Some(fox));
    assert_eq!(
        updated.favicon_path.as_deref(),
        Some("/work/project/custom.svg")
    );
    assert_eq!(updated.default_thread_env_mode.as_deref(), Some("worktree"));

    let by_id = existing(&service, project_id).await;
    let by_workspace = service.get_by_workspace_root("/work/project/", false).await;
    assert_eq!(by_workspace.unwrap().unwrap().id, project_id);
    assert!(by_id.auto_pull);
    assert_eq!(by_id.project_icon, updated.project_icon);
    assert_eq!(by_id.favicon_path, updated.favicon_path);
    assert_eq!(by_id.default_thread_env_mode.as_deref(), Some("worktree"));
    let reset = service
        .update(ProjectUpdateInput {
            auto_pull: Some(false),
            project_icon: Some(None),
            favicon_path: Some(None),
            default_thread_env_mode: Some(None),
            ..update_input("project:reset-appearance", project_id)
        })
        .await
        .unwrap();
    assert!(!reset.auto_pull);
    assert_eq!(reset.project_icon, None);
    wait_for_project(&fixture, &service, project_id, |project| {
        project.favicon_path == icon
    })
    .await;
    assert_eq!(reset.default_thread_env_mode, None);
    let snapshot = service.snapshot().await.unwrap();
    assert_eq!(ids(&snapshot.projects), [project_id]);
    assert_eq!(snapshot.updated_at, "2026-06-20T10:00:00.000Z");

    let deleted = service.delete(delete_input("project:delete", project_id));
    assert!(deleted.await.unwrap().deleted_at.is_some());
    assert_eq!(service.get_by_id(project_id, false).await.unwrap(), None);
    assert!(service.get_by_id(project_id, true).await.unwrap().is_some());
    assert_eq!(service.snapshot().await.unwrap().projects, []);

    let changes = fixture
        .rows(
            "SELECT event_type FROM orchestration_events
             WHERE aggregate_kind = 'project' AND stream_id = 'project:service-test'
             ORDER BY sequence ASC",
        )
        .await;
    assert_eq!(
        changes.concat(),
        [
            "project.created",
            "project.meta-updated",
            "project.meta-updated",
            "project.deleted"
        ]
    );
}

#[tokio::test]
async fn keeps_a_valid_tracked_folder_list_and_refuses_the_others() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let project_id = "project:tracked-folders";
    let (_work, work) = temp_directory("project-tracked-");
    std::fs::create_dir_all(native(format!("{work}/app/packages/web"))).unwrap();
    std::fs::create_dir(native(format!("{work}/api"))).unwrap();
    std::fs::write(native(format!("{work}/notes.txt")), "not a folder\n").unwrap();
    let too_many = (0..129).map(|index| folder(format!("/work/other/{index}")));
    let app = native(format!("{work}/app"));
    let invalid = [
        (
            "relative",
            vec![folder("sibling")],
            "Tracked folder 'sibling' must be an absolute path.".to_owned(),
        ),
        (
            "own-folder",
            vec![folder(native(format!("{work}/app/")))],
            "The project's own folder is always part of it; track other folders.".to_owned(),
        ),
        (
            "parent",
            vec![folder(work.clone())],
            format!("Tracked folder '{work}' contains the project's own folder."),
        ),
        (
            "duplicate",
            vec![
                folder(native(format!("{work}/api"))),
                folder(native(format!("{work}/api/"))),
            ],
            format!(
                "Tracked folder '{}' is listed twice.",
                native(format!("{work}/api"))
            ),
        ),
        (
            "too-many",
            too_many.collect(),
            "A project tracks at most 128 added folders; 129 were given.".to_owned(),
        ),
        (
            "missing",
            vec![folder(native(format!("{work}/gone")))],
            format!(
                "'{}' is not a folder on this machine.",
                native(format!("{work}/gone"))
            ),
        ),
        (
            "file",
            vec![folder(native(format!("{work}/notes.txt")))],
            format!(
                "'{}' is not a folder on this machine.",
                native(format!("{work}/notes.txt"))
            ),
        ),
    ];
    let create = |key: &str, folders: Vec<ProjectTrackedFolder>| {
        service.create(ProjectCreateInput {
            tracked_folders: Some(folders),
            ..create_input(
                &format!("tracked:create:{key}"),
                project_id,
                "Tracked",
                &app,
            )
        })
    };
    let update = |key: &str, change: ProjectUpdateInput| {
        service.update(ProjectUpdateInput {
            command_id: format!("command:tracked:update:{key}"),
            project_id: project_id.to_owned(),
            ..change
        })
    };
    let listed = |folders: &[ProjectTrackedFolder]| ProjectUpdateInput {
        tracked_folders: Some(folders.to_vec()),
        ..Default::default()
    };

    for (key, folders, message) in &invalid {
        let refused = create(key, folders.clone()).await.unwrap_err();
        assert_eq!(refused.tag(), "ProjectInvalidError", "{key}");
        assert_eq!(refused.message(), *message);
    }
    let tracked = vec![
        folder(native(format!("{work}/api"))),
        folder(native(format!("{work}/app/packages/web"))),
    ];
    let given = vec![folder(native(format!("{work}/api/"))), tracked[1].clone()];
    let created = create("valid", given).await.unwrap();
    assert_eq!(created.tracked_folders, tracked);

    for (key, folders, message) in &invalid {
        let refused = update(key, listed(folders)).await.unwrap_err();
        assert_eq!(refused.tag(), "ProjectInvalidError", "{key}");
        assert_eq!(refused.message(), *message);
    }
    // The kept list is checked against the new folder, and stays as it was when refused.
    let onto = ProjectUpdateInput {
        workspace_root: Some(native(format!("{work}/api"))),
        ..Default::default()
    };
    let refused = update("move-onto", onto).await.unwrap_err();
    assert_eq!(refused.tag(), "ProjectInvalidError");
    let renamed = ProjectUpdateInput {
        title: Some("Renamed".to_owned()),
        ..Default::default()
    };
    let renamed = update("rename", renamed).await.unwrap();
    assert_eq!(renamed.tracked_folders, tracked);
    assert_eq!(
        existing(&service, project_id).await.tracked_folders,
        tracked
    );
    // One folder out or in applies to the list the project has, not to one a client read.
    let untrack = ProjectUpdateInput {
        untrack_folders: Some(vec![native(format!("{work}/api/"))]),
        ..Default::default()
    };
    let untracked = update("untrack", untrack).await.unwrap();
    assert_eq!(untracked.tracked_folders, tracked[1..]);
    let track = ProjectUpdateInput {
        track_folders: Some(tracked.clone()),
        ..Default::default()
    };
    let reversed: Vec<_> = tracked.iter().rev().cloned().collect();
    assert_eq!(
        update("track", track).await.unwrap().tracked_folders,
        reversed
    );
    update("reorder", listed(&tracked)).await.unwrap();
    // A folder already tracked may go missing; only one being added has to be there.
    std::fs::remove_dir_all(native(format!("{work}/api"))).unwrap();
    let gone = update("gone", listed(&tracked)).await.unwrap();
    assert_eq!(gone.tracked_folders, tracked);
    let cleared = update("clear", listed(&[])).await.unwrap();
    assert_eq!(cleared.tracked_folders, []);

    // A moved project lists the repositories of the folder it moved to, without being told.
    let (_moved, moved) = temp_directory("project-moved-");
    std::fs::create_dir_all(native(format!("{moved}/web/.git"))).unwrap();
    let to = ProjectUpdateInput {
        workspace_root: Some(moved.clone()),
        ..Default::default()
    };
    assert_eq!(
        update("move", to).await.unwrap().tracked_folders,
        [ProjectTrackedFolder {
            path: native(format!("{moved}/web")),
            name: "web".to_owned(),
            discovered: Some(true),
        }]
    );
}

#[tokio::test]
async fn recreates_a_projects_missing_folder_only_when_asked() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let project_id = "project:missing-folder";
    let root = "/work/missing-folder";
    let input = create_input("missing:create", project_id, "Missing", root);
    service.create(input).await.unwrap();
    let last = || fixture.normalized_roots.lock().unwrap().last().cloned();
    for (key, asked, create) in [("plain", None, false), ("recreate", Some(true), true)] {
        service
            .update(ProjectUpdateInput {
                workspace_root: Some(root.to_owned()),
                create_workspace_root_if_missing: asked,
                ..update_input(&format!("missing:{key}"), project_id)
            })
            .await
            .unwrap();
        assert_eq!(last(), Some((root.to_owned(), create)));
    }
}

#[tokio::test]
async fn auto_bootstraps_a_workspace_exactly_once() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let input = |command: &str, project_id: &str| {
        create_input(command, project_id, "Bootstrap", "/work/bootstrap/")
    };
    let first = service.bootstrap(input("bootstrap:first", "project:bootstrap"));
    let first = first.await.unwrap();
    let second = service.bootstrap(input("bootstrap:second", "project:bootstrap:unused"));
    let second = second.await.unwrap();
    assert!(first.created);
    assert!(!second.created);
    assert_eq!(second.project.id, first.project.id);
}

#[tokio::test]
async fn commits_the_event_the_row_and_the_receipt_together_once_per_command_id() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let project_id = "project:retry";
    let input = create_input("retry:create", project_id, "Retry", "/work/retry");
    let mut first = service.create(input.clone()).await.unwrap();
    let mut retried = service.create(input).await.unwrap();
    // The enrichment queued by the first create may have landed by the retry.
    for project in [&mut first, &mut retried] {
        project.repository_identity = None;
        project.favicon_path = None;
    }
    assert_eq!(retried, first);
    let update = ProjectUpdateInput {
        auto_pull: Some(true),
        ..update_input("retry:update", project_id)
    };
    service.update(update.clone()).await.unwrap();
    service.update(update).await.unwrap();

    let committed = fixture
        .rows(
            "SELECT events.event_type, receipts.status, receipts.aggregate_kind,
               events.sequence = receipts.result_sequence
             FROM orchestration_events AS events
             JOIN orchestration_command_receipts AS receipts
               ON receipts.command_id = events.command_id
             WHERE events.stream_id = 'project:retry'
             ORDER BY events.sequence",
        )
        .await;
    assert_eq!(
        json!(committed),
        json!([
            ["project.created", "accepted", "project", 1],
            ["project.meta-updated", "accepted", "project", 1],
        ])
    );
    assert!(existing(&service, project_id).await.auto_pull);
}

#[tokio::test]
async fn replays_a_rejected_receipt_instead_of_re_planning_the_command() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let project_id = "project:rejected";
    let input = create_input("rejected:create", project_id, "Rejected", "/work/rejected");
    service.create(input).await.unwrap();
    let with_script = |id: &str| ProjectUpdateInput {
        scripts: Some(vec![script(id, "Invalid", "true", "play")]),
        ..update_input("rejected:script", project_id)
    };
    let first = service.update(with_script("Not.Valid")).await.unwrap_err();
    assert_eq!(first.tag(), "ProjectInvalidError");
    assert!(
        (first.message()).contains("Script IDs must be 1-24 lowercase letters"),
        "{first}"
    );
    let replayed = service.update(with_script("valid")).await.unwrap_err();
    assert_eq!(replayed.tag(), first.tag());
    assert_eq!(replayed.message(), first.message());
    let receipts = fixture
        .rows(
            "SELECT status, aggregate_id FROM orchestration_command_receipts
             WHERE command_id = 'command:rejected:script'",
        )
        .await;
    assert_eq!(json!(receipts), json!([["rejected", project_id]]));
    let events = fixture
        .rows(
            "SELECT sequence FROM orchestration_events
             WHERE command_id = 'command:rejected:script'",
        )
        .await;
    assert_eq!(json!(events), json!([]));
    assert_eq!(existing(&service, project_id).await.scripts, []);
    assert_eq!(fixture.settings.overrides(project_id), None);
}

#[tokio::test]
async fn saves_a_projects_actions_where_settings_reads_them() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let settings = &fixture.settings;
    let project_id = "project:actions";
    let action = script(
        "likec4-start",
        "LikeC4 podgląd",
        "npx -y likec4@latest start",
        "play",
    );
    service
        .create(ProjectCreateInput {
            scripts: Some(vec![action.clone()]),
            ..create_input("actions:create", project_id, "Actions", "/work/actions")
        })
        .await
        .unwrap();
    let scripts = |settings: &TestSettings| {
        settings.overrides(project_id).unwrap()["defaultProjectScripts"].clone()
    };
    assert_eq!(scripts(settings), json!([action]));
    settings.update(json!({
        "projectSettingsOverrides": {
            project_id: { "defaultProjectScripts": [action], "defaultThreadEnvMode": "worktree" },
        },
    }));
    let clear = ProjectUpdateInput {
        scripts: Some(Vec::new()),
        ..update_input("actions:update", project_id)
    };
    service.update(clear.clone()).await.unwrap();
    assert_eq!(
        settings.overrides(project_id),
        Some(json!({ "defaultProjectScripts": [], "defaultThreadEnvMode": "worktree" }))
    );
    // A retried command must not put its old actions back over a later edit.
    settings.update(json!({
        "projectSettingsOverrides": { project_id: { "defaultProjectScripts": [action] } },
    }));
    service.update(clear).await.unwrap();
    assert_eq!(scripts(settings), json!([action]));
}

#[tokio::test]
async fn saves_a_projects_default_model_in_its_settings_overrides() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let settings = &fixture.settings;
    let project_id = "project:default-model";
    let model_selection = json!({
        "instanceId": "claudeAgent",
        "model": "claude-sonnet-5-5",
        "options": [{ "id": "effort", "value": "medium" }],
    });
    settings.update(json!({
        "projectSettingsOverrides": { project_id: { "defaultThreadEnvMode": "worktree" } },
    }));
    let input = create_input(
        "default-model:create",
        project_id,
        "Default model",
        "/work/default-model",
    );
    service.create(input).await.unwrap();
    service
        .update(ProjectUpdateInput {
            default_model_selection: Some(Some(model_selection.clone())),
            ..update_input("default-model:update", project_id)
        })
        .await
        .unwrap();
    assert_eq!(
        settings.overrides(project_id),
        Some(json!({
            "defaultThreadEnvMode": "worktree",
            "defaultModelSelection": model_selection,
        }))
    );
    // A cleared default leaves the entry, so the project inherits the machine's again.
    service
        .update(ProjectUpdateInput {
            default_model_selection: Some(None),
            default_thread_env_mode: Some(None),
            auto_pull: Some(true),
            ..update_input("default-model:clear", project_id)
        })
        .await
        .unwrap();
    assert_eq!(
        settings.overrides(project_id),
        Some(json!({ "defaultAutoPull": true }))
    );
}

#[tokio::test]
async fn rejects_a_workspace_another_active_project_holds() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let holder = "project:conflict:holder";
    let mover = "project:conflict:mover";
    for (id, key, root) in [
        (holder, "conflict:holder", "/work/conflict"),
        (mover, "conflict:mover", "/work/conflict-mover"),
    ] {
        let created = service.create(create_input(key, id, "Conflict", root));
        created.await.unwrap();
    }
    let refused = service
        .update(ProjectUpdateInput {
            workspace_root: Some("/work/conflict".to_owned()),
            ..update_input("conflict:move", mover)
        })
        .await
        .unwrap_err();
    assert_eq!(refused.tag(), "ProjectConflictError");
    assert_eq!(
        refused.message(),
        "Workspace /work/conflict already belongs to project project:conflict:holder."
    );
    assert_eq!(
        existing(&service, mover).await.workspace_root,
        "/work/conflict-mover"
    );
}

#[tokio::test]
async fn refuses_a_wsl_share_path_on_windows_and_allows_it_elsewhere() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let on_windows = make(ProjectServiceDeps {
        is_windows: true,
        ..fixture.deps.clone()
    });
    let share = "\\\\wsl.localhost\\Ubuntu\\home\\ubuntu\\repo";
    let old_share = "\\\\wsl$\\Ubuntu\\home\\ubuntu\\repo";
    let input = create_input("wsl-share", "project:wsl-share", "WSL", old_share);
    let refused = on_windows.create(input).await.unwrap_err();
    assert_eq!(refused.tag(), "ProjectInvalidError");
    assert_eq!(
        refused.message(),
        format!("{old_share} is inside WSL. Add it to the WSL backend instead of the Windows one.")
    );
    // Refused before the share is touched.
    assert_eq!(*fixture.normalized_roots.lock().unwrap(), []);
    let project = service.get_by_id("project:wsl-share", false).await;
    assert_eq!(project.unwrap(), None);

    let mover = "project:wsl-share:mover";
    let root = "C:\\work\\wsl-share-mover";
    let input = create_input("wsl-share:mover", mover, "Mover", root);
    on_windows.create(input).await.unwrap();
    let refused = on_windows
        .update(ProjectUpdateInput {
            workspace_root: Some(share.to_owned()),
            ..update_input("wsl-share:move", mover)
        })
        .await
        .unwrap_err();
    assert_eq!(refused.tag(), "ProjectInvalidError");

    let input = create_input("wsl-share:linux", "project:wsl-share:linux", "Linux", share);
    assert_eq!(service.create(input).await.unwrap().title, "Linux");
}

#[tokio::test]
async fn replays_a_workspace_conflict_after_the_workspace_frees_up() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let holder = "project:freed:holder";
    let input = create_input("freed:holder", holder, "Holder", "/work/freed");
    service.create(input).await.unwrap();
    let claim = create_input("freed:claim", "project:freed:claim", "Claim", "/work/freed");
    let first = service.create(claim.clone()).await.unwrap_err();
    let deleted = service.delete(delete_input("freed:delete", holder));
    deleted.await.unwrap();
    let replayed = service.create(claim).await.unwrap_err();
    let (ProjectServiceError::Conflict(first), ProjectServiceError::Conflict(replayed)) =
        (first, replayed)
    else {
        panic!("both claims conflict");
    };
    assert_eq!(replayed, first);
    let claimed = service.get_by_id("project:freed:claim", true).await;
    assert_eq!(claimed.unwrap(), None);
}

#[tokio::test]
async fn returns_the_deleted_project_when_a_completed_delete_is_retried() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let project_id = "project:delete-retry";
    let input = create_input(
        "delete-retry:create",
        project_id,
        "Delete retry",
        "/work/delete-retry",
    );
    service.create(input).await.unwrap();
    // Enrichment landing between the two deletes would change the project the retry reads.
    wait_for_project(&fixture, &service, project_id, |project| {
        project.favicon_path.is_some() && project.repository_identity.is_some()
    })
    .await;
    let input = delete_input("delete-retry:delete", project_id);
    let deleted = service.delete(input.clone()).await.unwrap();
    assert_eq!(service.delete(input).await.unwrap(), deleted);
    let events = fixture
        .rows(
            "SELECT command_id FROM orchestration_events
             WHERE stream_id = 'project:delete-retry' AND event_type = 'project.deleted'",
        )
        .await;
    assert_eq!(json!(events), json!([["command:delete-retry:delete"]]));
}

#[tokio::test]
async fn treats_a_deleted_project_as_missing_for_updates_and_new_deletes() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let project_id = "project:deleted-target";
    let input = create_input(
        "deleted-target:create",
        project_id,
        "Deleted target",
        "/work/deleted-target",
    );
    service.create(input).await.unwrap();
    let deleted = service.delete(delete_input("deleted-target:delete", project_id));
    deleted.await.unwrap();
    let again = service.delete(delete_input("deleted-target:delete-again", project_id));
    let again = again.await.unwrap_err();
    assert_eq!(again.tag(), "ProjectNotFoundError");
    assert_eq!(
        again.message(),
        "Project project:deleted-target was not found."
    );
    let updated = service.update(update_input("deleted-target:update", project_id));
    assert_eq!(updated.await.unwrap_err().tag(), "ProjectNotFoundError");
    let events = fixture
        .rows(
            "SELECT event_type FROM orchestration_events
             WHERE stream_id = 'project:deleted-target' ORDER BY sequence ASC",
        )
        .await;
    assert_eq!(events.concat(), ["project.created", "project.deleted"]);
}

#[tokio::test]
async fn rolls_back_the_event_and_receipt_when_the_row_write_fails() {
    let fixture = Fixture::new();
    let service = fixture.service();
    let project_id = "project:atomic";
    fixture
        .execute(
            "CREATE TRIGGER fail_project_row BEFORE INSERT ON projection_projects
             WHEN NEW.project_id = 'project:atomic'
             BEGIN SELECT RAISE(ABORT, 'injected row failure'); END",
        )
        .await;
    let input = create_input("atomic:create", project_id, "Atomic", "/work/atomic");
    let failure = service.create(input.clone()).await.unwrap_err();
    assert_eq!(failure.tag(), "ProjectOperationError");
    assert_eq!(
        failure.message(),
        "Project operation 'dispatch-project-command' failed for project:atomic."
    );
    let leftovers = fixture
        .rows(
            "SELECT
               (SELECT COUNT(*) FROM orchestration_events
                WHERE command_id = 'command:atomic:create') +
               (SELECT COUNT(*) FROM orchestration_command_receipts
                WHERE command_id = 'command:atomic:create') +
               (SELECT COUNT(*) FROM projection_projects WHERE project_id = 'project:atomic')",
        )
        .await;
    assert_eq!(json!(leftovers), json!([[0]]));
    fixture.execute("DROP TRIGGER fail_project_row").await;
    assert_eq!(service.create(input).await.unwrap().id, project_id);
}

#[tokio::test]
async fn keeps_project_snapshots_available_when_optional_metadata_enrichment_fails() {
    let fixture = Fixture::with_metadata(
        Arc::new(Repositories(Box::new(|_| None))),
        Arc::new(Icons(Box::new(|root| {
            Err(ProjectFaviconResolutionError {
                operation: FaviconOperation::StatCandidate,
                workspace_root: root.to_owned(),
                relative_path: None,
                absolute_path: None,
                cause: FaviconCause::Io("permission denied".to_owned()),
            })
        }))),
    );
    let service = fixture.service();
    let project_id = "project:failed-enrichment";
    let input = create_input(
        "failed-enrichment:create",
        project_id,
        "Still visible",
        "/work/failed-enrichment",
    );
    service.create(input).await.unwrap();
    let snapshot = service.snapshot().await.unwrap();
    assert_eq!(ids(&snapshot.projects), [project_id]);
    assert_eq!(snapshot.projects[0].title, "Still visible");
    assert_eq!(snapshot.projects[0].repository_identity, None);
    assert_eq!(snapshot.projects[0].favicon_path, None);
}

#[tokio::test]
async fn invalidates_workspace_derived_metadata_when_a_project_moves() {
    let version = Arc::new(AtomicU32::new(1));
    let (identified, iconed) = (Arc::clone(&version), Arc::clone(&version));
    let fixture = Fixture::with_metadata(
        Arc::new(Repositories(Box::new(move |root| {
            let version = identified.load(Ordering::SeqCst);
            identity(format!("example.test/v{version}{root}"), root)
        }))),
        Arc::new(Icons(Box::new(move |root| {
            let version = iconed.load(Ordering::SeqCst);
            Ok(Some(format!("{root}/favicon-v{version}.svg")))
        }))),
    );
    let service = fixture.service();
    let project_id = "project:moved-enrichment";
    let input = create_input(
        "moved-enrichment:create",
        project_id,
        "Moved",
        "/work/original",
    );
    service.create(input).await.unwrap();
    let icon =
        |path: &'static str| move |project: &Project| project.favicon_path.as_deref() == Some(path);
    let first = icon("/work/original/favicon-v1.svg");
    wait_for_project(&fixture, &service, project_id, first).await;
    let move_to = |key: &str, root: &str| {
        service.update(ProjectUpdateInput {
            workspace_root: Some(root.to_owned()),
            ..update_input(&format!("moved-enrichment:{key}"), project_id)
        })
    };

    version.store(2, Ordering::SeqCst);
    move_to("away", "/work/temporary").await.unwrap();
    service.snapshot().await.unwrap();

    version.store(3, Ordering::SeqCst);
    move_to("return", "/work/original").await.unwrap();
    let third = icon("/work/original/favicon-v3.svg");
    wait_for_project(&fixture, &service, project_id, third).await;
}

struct SharedIcons(Arc<ProjectFaviconResolver>);

impl FaviconResolver for SharedIcons {
    fn resolve_path<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectFaviconResolutionError>> {
        FaviconResolver::resolve_path(self.0.as_ref(), workspace_root)
    }

    fn invalidate(&self, workspace_root: &str) {
        FaviconResolver::invalidate(self.0.as_ref(), workspace_root);
    }
}

#[tokio::test]
async fn resolves_a_restored_icon_immediately_after_reselecting_its_saved_path() {
    let (_cwd, cwd) = temp_directory("project-icon-reselect-");
    let icon_path = native(format!("{cwd}/icon.svg"));
    let resolver = Arc::new(ProjectFaviconResolver::make(
        "/work/home".to_owned(),
        t3_project_file_loader::layer(),
    ));
    let fixture = Fixture::with_metadata(
        Arc::new(Repositories(Box::new(|_| None))),
        Arc::new(SharedIcons(Arc::clone(&resolver))),
    );
    let service = fixture.service();
    let project_id = "project:icon-reselect";
    let input = create_input("icon-reselect:create", project_id, "Icon reselection", &cwd);
    service.create(input).await.unwrap();
    let select = |key: &str| {
        service.update(ProjectUpdateInput {
            favicon_path: Some(Some("icon.svg".to_owned())),
            ..update_input(&format!("icon-reselect:{key}"), project_id)
        })
    };
    let resolved = || resolver.resolve_path(&cwd, Some("icon.svg"));
    select("missing").await.unwrap();
    assert_eq!(resolved().await.unwrap(), None);
    std::fs::write(&icon_path, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>").unwrap();
    assert_eq!(resolved().await.unwrap(), None);
    select("restored").await.unwrap();
    assert_eq!(resolved().await.unwrap(), Some(icon_path));
}

#[tokio::test]
async fn refuses_a_worktree_container_as_a_new_project_and_as_a_new_workspace_root() {
    let (_folder, folder) = temp_directory("project-container-");
    let source = native(format!("{folder}/source"));
    let container = native(format!("{folder}/container"));
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir(&container).unwrap();
    git(&source, &["init", "-b", "develop"]);
    std::fs::write(native(format!("{source}/README.md")), "readme\n").unwrap();
    git(&source, &["add", "README.md"]);
    git(&source, &["commit", "-m", "init"]);
    let bare = native(format!("{container}/.bare"));
    git(&folder, &["clone", "--bare", &source, &bare]);
    std::fs::write(native(format!("{container}/.git")), "gitdir: ./.bare\n").unwrap();
    git(&container, &["worktree", "add", "develop", "develop"]);

    let fixture = Fixture::new();
    let service = fixture.service();
    // As cloned the container is bare; Initialize Git or a config edit clears core.bare.
    for core_bare in ["true", "false"] {
        git(&container, &["config", "core.bare", core_bare]);
        let refused = service
            .create(create_input(
                &format!("container:create:{core_bare}"),
                &format!("project:container:{core_bare}"),
                "Container",
                &container,
            ))
            .await
            .unwrap_err();
        assert_eq!(
            refused.tag(),
            "ProjectInvalidError",
            "core.bare={core_bare}"
        );
        assert!(refused.message().contains("Add one of its worktrees"));
        let project = service.get_by_workspace_root(&container, false).await;
        assert_eq!(project.unwrap(), None);
    }

    let project_id = "project:container:worktree";
    let root = native(format!("{container}/develop"));
    let input = create_input("container:worktree", project_id, "Worktree", &root);
    service.create(input).await.unwrap();
    let refused = service
        .update(ProjectUpdateInput {
            workspace_root: Some(container.clone()),
            ..update_input("container:move", project_id)
        })
        .await
        .unwrap_err();
    assert_eq!(refused.tag(), "ProjectInvalidError");
    assert_eq!(existing(&service, project_id).await.workspace_root, root);
}

#[tokio::test]
async fn serializes_two_projects_claiming_the_same_workspace_root() {
    let fixture = Fixture::new();
    let gate = Arc::new(GatedSink::new(&fixture, |input| {
        input.project_id == "project:race:first"
    }));
    let service = Arc::new(fixture.service_over(Arc::clone(&gate) as Arc<dyn ProjectEventSink>));
    let claim = |name: &str| {
        let service = Arc::clone(&service);
        let input = create_input(
            &format!("race:{name}"),
            &format!("project:race:{name}"),
            name,
            "/work/race",
        );
        tokio::spawn(async move { service.create(input).await })
    };
    let first = claim("first");
    gate.reached.notified().await;
    let second = claim("second");
    let waiting = "project:race:second".to_owned();
    until(|| service.inner.project_locks.active_keys().contains(&waiting)).await;
    tokio::task::yield_now().await;
    assert!(!second.is_finished());
    gate.release.notify_one();
    assert_eq!(first.await.unwrap().unwrap().id, "project:race:first");
    let refused = second.await.unwrap().unwrap_err();
    assert_eq!(refused.tag(), "ProjectConflictError");
}

#[tokio::test]
async fn keeps_a_folder_added_while_a_scan_of_the_project_folder_waited_to_commit() {
    let (_root, root) = temp_directory("project-folder-sync-");
    let (_elsewhere, elsewhere) = temp_directory("project-elsewhere-");
    let fixture = Fixture::new();
    let gate = Arc::new(GatedSink {
        watched: |input| input.command_id.starts_with("project-folders:"),
        ..GatedSink::new(&fixture, |input| {
            input.command_id == "command:folder-sync:track"
        })
    });
    let service = Arc::new(fixture.service_over(Arc::clone(&gate) as Arc<dyn ProjectEventSink>));
    let project_id = "project:folder-sync";
    let input = create_input("folder-sync:create", project_id, "Folder sync", &root);
    service.create(input).await.unwrap();
    let added = ProjectTrackedFolder {
        path: elsewhere,
        name: "Elsewhere".to_owned(),
        discovered: None,
    };
    let update = tokio::spawn({
        let service = Arc::clone(&service);
        let input = ProjectUpdateInput {
            tracked_folders: Some(vec![added.clone()]),
            ..update_input("folder-sync:track", project_id)
        };
        async move { service.update(input).await }
    });
    gate.reached.notified().await;
    // The scan starts from a row that does not hold the added folder yet.
    std::fs::create_dir_all(native(format!("{root}/api/.git"))).unwrap();
    fixture.clock.fetch_add(31_000, Ordering::SeqCst);
    existing(&service, project_id).await;
    gate.release.notify_one();
    update.await.unwrap().unwrap();
    gate.settled.notified().await;
    let api = ProjectTrackedFolder {
        path: native(format!("{root}/api")),
        name: "api".to_owned(),
        discovered: Some(true),
    };
    assert_eq!(
        existing(&service, project_id).await.tracked_folders,
        [api, added]
    );
}

#[tokio::test]
async fn rejects_an_update_that_waited_on_the_lock_while_its_project_was_deleted() {
    let fixture = Fixture::new();
    let gate = Arc::new(GatedSink::new(&fixture, |input| {
        input.command_type == "project.delete"
    }));
    let service = Arc::new(fixture.service_over(Arc::clone(&gate) as Arc<dyn ProjectEventSink>));
    let project_id = "project:update-race";
    let input = create_input(
        "update-race:create",
        project_id,
        "Update race",
        "/work/update-race",
    );
    service.create(input).await.unwrap();
    let deletion = tokio::spawn({
        let service = Arc::clone(&service);
        async move {
            service
                .delete(delete_input("update-race:delete", project_id))
                .await
        }
    });
    gate.reached.notified().await;
    let input = ProjectUpdateInput {
        title: Some("Too late".to_owned()),
        ..update_input("update-race:update", project_id)
    };
    let mut update = std::pin::pin!(service.update(input));
    // Nothing before the project's lock waits on another task, so one poll gets there.
    assert!(futures::poll!(update.as_mut()).is_pending());
    gate.release.notify_one();
    let deleted = deletion.await.unwrap().unwrap();
    assert!(deleted.deleted_at.is_some());
    let refused = update.await.unwrap_err();
    assert_eq!(refused.tag(), "ProjectNotFoundError");
    let receipts = fixture
        .rows(
            "SELECT status FROM orchestration_command_receipts
             WHERE command_id = 'command:update-race:update'",
        )
        .await;
    assert_eq!(json!(receipts), json!([["rejected"]]));
    let events = fixture
        .rows(
            "SELECT event_type FROM orchestration_events
             WHERE stream_id = 'project:update-race' ORDER BY sequence ASC",
        )
        .await;
    assert_eq!(events.concat(), ["project.created", "project.deleted"]);
    let project = service.get_by_id(project_id, true).await.unwrap().unwrap();
    assert_eq!(project.title, "Update race");
}

// ProjectService.test.ts has no case for the reads below.
#[tokio::test]
async fn scans_the_project_for_a_threads_removed_managed_worktree() {
    let fixture = Fixture::new();
    let (_folder, root) = temp_directory("t3-scan-directory-");
    let service = make(ProjectServiceDeps {
        worktrees_dir: native(format!("{root}/worktrees")),
        ..fixture.deps.clone()
    });
    let project_root = native(format!("{root}/project"));
    let created = service.create(create_input("scan", "project:scan", "Scan", &project_root));
    created.await.unwrap();
    let worktree = |name: &str| native(format!("{root}/worktrees/project/{name}"));
    let elsewhere = native(format!("{root}/elsewhere/feature"));
    let threads = [
        ("removed", worktree("removed"), Some("t3/removed")),
        ("existing", worktree("existing"), Some("t3/existing")),
        ("without-branch", worktree("without-branch"), None),
        ("unmanaged", elsewhere.clone(), Some("t3/unmanaged")),
    ];
    let events = (threads.iter())
        .map(|(thread_id, worktree_path, branch)| {
            let mut event = native_thread_created("project:scan", thread_id);
            event["payload"]["worktreePath"] = json!(worktree_path);
            event["payload"]["branch"] = json!(branch);
            event
        })
        .collect();
    let written = fixture.sink.write(WriteWithEffectsInput {
        events,
        ..Default::default()
    });
    written.await.unwrap();
    std::fs::create_dir_all(worktree("existing")).unwrap();

    let removed = worktree("removed");
    assert_eq!(
        service.workspace_scan_directory(&removed).await,
        project_root
    );
    for itself in [
        worktree("existing"),
        worktree("without-branch"),
        worktree("no-thread"),
        elsewhere,
    ] {
        assert_eq!(service.workspace_scan_directory(&itself).await, itself);
    }
    service
        .delete(delete_input("scan", "project:scan"))
        .await
        .unwrap_err();
    let forced = ProjectDeleteInput {
        force: Some(true),
        ..delete_input("scan-forced", "project:scan")
    };
    service.delete(forced).await.unwrap();
    assert_eq!(service.workspace_scan_directory(&removed).await, removed);
}

#[tokio::test]
async fn lists_project_shells_with_their_enrichment() {
    let fixture = Fixture::new();
    let service = fixture.service();
    for name in ["one", "two"] {
        let root = format!("/work/{name}");
        let created = service.create(create_input(name, &format!("project:{name}"), name, &root));
        created.await.unwrap();
    }
    let enrichment = &fixture.deps.project_enrichment;
    let mut changes = enrichment.subscribe_changes();
    enrichment.request("/work/one");
    while enrichment.peek("/work/one").repository_identity.is_none() {
        changes.take().await.unwrap();
    }
    let shell = service.get_shell("project:one").await.unwrap().unwrap();
    assert_eq!(shell["id"], "project:one");
    assert_eq!(shell["workspaceRoot"], "/work/one");
    assert_eq!(
        shell["repositoryIdentity"]["canonicalKey"],
        "github.com/t3tools/one"
    );
    assert_eq!(service.get_shell("project:unknown").await.unwrap(), None);
    let shell_ids = |shells: Vec<Value>| -> Vec<String> {
        (shells.iter())
            .map(|shell| shell["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let every = service.list_shells(None).await.unwrap();
    assert_eq!(shell_ids(every), ["project:one", "project:two"]);
    let picked = ["project:two".to_owned()];
    let picked = service.list_shells(Some(&picked)).await.unwrap();
    assert_eq!(shell_ids(picked), ["project:two"]);
}
